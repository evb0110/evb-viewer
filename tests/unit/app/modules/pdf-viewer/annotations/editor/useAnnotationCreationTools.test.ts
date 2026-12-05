import {describe, expect, it} from 'vitest';
import {toLegacyShapeAnnotation} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import {isNativeShapeEligible} from '@app/modules/pdf-viewer/runtime/save/nativeShapeMutations';
import type {IAnnotationEditorSurface} from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import {useAnnotationCreationTools} from '@app/modules/pdf-viewer/annotations/editor/useAnnotationCreationTools';
import {computed} from 'vue';
import type {TDrawableShapeType} from '@app/types/annotations';

function drawThrough(
    tools: ReturnType<typeof useAnnotationCreationTools>,
    tool: TDrawableShapeType,
    [origin, ...points]: Array<{
        x: number;
        y: number;
    }>,
) {
    let draft = tools.beginShape(0, tool, origin!)!;
    for (const point of points) {
        draft = tools.updateShape(draft, point, origin!);
    }
    return draft;
}

describe('useAnnotationCreationTools', () => {
    it.each(['rectangle', 'circle'] as const)('keeps the original %s anchor through reverse drag and duplicate release', (tool) => {
        const tools = useAnnotationCreationTools({surface: {settings: computed(() => null)} as IAnnotationEditorSurface});
        const origin = {
            x: 0.8,
            y: 0.8,
        };
        let draft = tools.beginShape(0, tool, origin)!;
        for (const value of [0.6, 0.4, 0.4]) {
            draft = tools.updateShape(
                draft,
                {
                    x: value,
                    y: value,
                },
                origin,
            );
        }
        const created = tools.finishShape(draft);
        expect(created?.rect).toEqual({
            left: 0.4,
            top: 0.4,
            width: 0.4,
            height: 0.4,
        });
    });

    it('splits a freehand stroke at the page edge instead of drawing along it', () => {
        const tools = useAnnotationCreationTools({surface: {settings: computed(() => null)} as IAnnotationEditorSurface});
        const created = tools.finishShape(
            drawThrough(tools, 'draw', [
                {
                    x: 0.2,
                    y: 0.7,
                },
                {
                    x: 0.6,
                    y: 1.2,
                },
                {
                    x: 0.8,
                    y: 1.2,
                },
                {
                    x: 0.8,
                    y: 0.7,
                },
            ]),
        );

        expect(created?.strokes).toHaveLength(2);
        expect(created!.strokes![0]![0]).toEqual({
            x: 0.2,
            y: 0.7,
        });
        expect(created!.strokes![0]![1]!.x).toBeCloseTo(0.44);
        expect(created!.strokes![0]![1]!.y).toBe(1);
        expect(created!.strokes![1]).toEqual([
            {
                x: 0.8,
                y: 1,
            },
            {
                x: 0.8,
                y: 0.7,
            },
        ]);
        expect(created!.points).toEqual(created!.strokes![0]);
        expect(created!.rect.left).toBeCloseTo(0.2);
        expect(created!.rect.width).toBeCloseTo(0.6);
        expect(created!.rect.top).toBeCloseTo(0.7);
        expect(created!.rect.height).toBeCloseTo(0.3);
        expect(isNativeShapeEligible(toLegacyShapeAnnotation(created!), 1)).toBe(true);
    });

    it('keeps a long reentry path when the stroke left the page almost at once', () => {
        const tools = useAnnotationCreationTools({surface: {settings: computed(() => null)} as IAnnotationEditorSurface});
        const created = tools.finishShape(
            drawThrough(tools, 'draw', [
                {
                    x: 0.9999,
                    y: 0.5,
                },
                {
                    x: 1.1,
                    y: 0.5,
                },
                {
                    x: 1.1,
                    y: 0.3,
                },
                {
                    x: 0.5,
                    y: 0.3,
                },
            ]),
        );

        expect(created?.strokes).toHaveLength(2);
        expect(created!.strokes![1]).toEqual([
            {
                x: 1,
                y: 0.3,
            },
            {
                x: 0.5,
                y: 0.3,
            },
        ]);
    });
});
