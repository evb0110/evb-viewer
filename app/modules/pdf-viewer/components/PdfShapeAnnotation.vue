<template>
    <g
        class="pdf-annotation-editor-entity pdf-annotation-editor-shape"
        :class="{
            'is-selected': selected,
            'is-original-appearance': originalAppearance,
            'has-fill': hasFill,
        }"
        :data-annotation-id="entity.identity.id"
        :data-pdf-annotation-id="entity.identity.pdfRef"
        data-annotation-kind="shape"
        :data-annotation-outside-page="isDrawnPastPageEdge ? '' : undefined"
        :style="shapeStyle"
    >
        <g
            v-for="pass in renderPasses"
            :key="pass"
            :data-annotation-hit-target="pass === 'hit' ? '' : undefined"
            :data-annotation-visual="pass === 'visual' ? '' : undefined"
            :class="`pdf-annotation-editor-shape__${pass}`"
        >
            <line
                v-if="entity.tool === 'line' || entity.tool === 'arrow'"
                :x1="line.x1"
                :y1="line.y1"
                :x2="line.x2"
                :y2="line.y2"
            />
            <ellipse
                v-else-if="entity.tool === 'circle'"
                v-bind="ellipse"
            />
            <template v-else-if="entity.tool === 'draw'">
                <component
                    :is="drawStrokeTag"
                    v-for="(points, index) in drawableStrokePoints"
                    :key="index"
                    :points="points"
                />
            </template>
            <rect
                v-else
                :x="entity.rect.left"
                :y="entity.rect.top"
                :width="entity.rect.width"
                :height="entity.rect.height"
            />
            <template v-if="pass === 'visual'">
                <component
                    :is="head.closed ? 'polygon' : 'polyline'"
                    v-for="(head, index) in arrowHeads"
                    :key="`head-${index}`"
                    class="pdf-annotation-editor-shape__arrowhead"
                    :class="{ 'is-open': !head.closed }"
                    :points="head.points"
                />
            </template>
        </g>
    </g>
</template>

<script setup lang="ts">
import type { IShapeEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { toPdfScaledCssLength } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import type { IAnnotationPageDimensions } from '@app/modules/pdf-viewer/engine/annotation-editor-geometry/annotationEditorGeometry';

const { entity, selected, originalAppearance, pageSize } = defineProps<{
    entity: IShapeEntity;
    selected: boolean;
    originalAppearance?: boolean;
    pageSize?: IAnnotationPageDimensions;
}>();
const renderPasses = ['hit', 'visual'] as const;
const hasFill = computed(() => Boolean(entity.fill && entity.fill !== 'none' && entity.fill !== 'transparent'));
const strokePointSets = computed(() => (entity.strokes?.length ? entity.strokes : entity.points ? [entity.points] : []));
const drawStrokeTag = computed(() => (entity.pdfSubtype === 'Polygon' ? 'polygon' : 'polyline'));
const drawableStrokePoints = computed(() => strokePointSets.value.filter((points) => points.length > 1).map(formatPoints));
const ellipse = computed(() => ({
    cx: entity.rect.left + entity.rect.width / 2,
    cy: entity.rect.top + entity.rect.height / 2,
    rx: Math.abs(entity.rect.width / 2),
    ry: Math.abs(entity.rect.height / 2),
}));
const linePoints = computed(() => (entity.points?.length ? entity.points : (entity.strokes?.[0] ?? [])));
// Drawing tools clamp to unit page space, but an imported line, polyline or
// ink annotation authored elsewhere is not clamped and legitimately paints
// past the page edge. Marking it here is what lets an observer tell that case
// apart from an overlay that drifted off its page.
const OUTSIDE_PAGE_EPSILON = 0.001;
function isCoordinatePastPageEdge(value: number) {
    return value < -OUTSIDE_PAGE_EPSILON || value > 1 + OUTSIDE_PAGE_EPSILON;
}
const isDrawnPastPageEdge = computed(() => {
    const { rect } = entity;
    if (
        isCoordinatePastPageEdge(rect.left) ||
        isCoordinatePastPageEdge(rect.top) ||
        isCoordinatePastPageEdge(rect.left + rect.width) ||
        isCoordinatePastPageEdge(rect.top + rect.height)
    ) {
        return true;
    }
    for (const points of strokePointSets.value) {
        for (const point of points) {
            if (isCoordinatePastPageEdge(point.x) || isCoordinatePastPageEdge(point.y)) {
                return true;
            }
        }
    }
    return false;
});
function formatPoints(
    points: ReadonlyArray<{
        x: number;
        y: number;
    }>,
) {
    return points.map((point) => `${point.x},${point.y}`).join(' ');
}
const line = computed(() => {
    const first = linePoints.value[0];
    const last = linePoints.value.at(-1);
    return {
        x1: first?.x ?? entity.rect.left,
        y1: first?.y ?? entity.rect.top,
        x2: last?.x ?? entity.rect.left + entity.rect.width,
        y2: last?.y ?? entity.rect.top + entity.rect.height,
    };
});
const arrowHeads = computed(() => {
    if (entity.tool !== 'line' && entity.tool !== 'arrow') {
        return [];
    }
    const page = pageSize ?? {
        width: 612,
        height: 792,
    };
    const endpoints = [
        {
            x: line.value.x1 * page.width,
            y: line.value.y1 * page.height,
        },
        {
            x: line.value.x2 * page.width,
            y: line.value.y2 * page.height,
        },
    ] as const;
    const styles = [entity.lineStartStyle ?? 'none', entity.lineEndStyle ?? (entity.tool === 'arrow' ? 'closedArrow' : 'none')];
    return styles.flatMap((style, index) => {
        if (style === 'none') {
            return [];
        }
        const tip = endpoints[index === 0 ? 0 : 1];
        const other = endpoints[index === 0 ? 1 : 0];
        const length = Math.hypot(tip.x - other.x, tip.y - other.y);
        if (!length) {
            return [];
        }
        const headLength = Math.min(length * 0.4, Math.max(6, entity.strokeWidth * 10));
        const halfWidth = headLength * 0.35;
        const ux = (tip.x - other.x) / length;
        const uy = (tip.y - other.y) / length;
        return [
            {
                closed: style === 'closedArrow',
                points: formatPoints(
                    [
                        {
                            x: tip.x - ux * headLength - uy * halfWidth,
                            y: tip.y - uy * headLength + ux * halfWidth,
                        },
                        tip,
                        {
                            x: tip.x - ux * headLength + uy * halfWidth,
                            y: tip.y - uy * headLength - ux * halfWidth,
                        },
                    ].map((point) => ({
                        x: point.x / page.width,
                        y: point.y / page.height,
                    })),
                ),
            },
        ];
    });
});
const shapeStyle = computed(() => ({
    '--annotation-stroke': entity.strokeColor,
    '--annotation-fill': entity.fill ?? 'none',
    '--annotation-opacity': String(entity.opacity),
    '--annotation-stroke-width': toPdfScaledCssLength(entity.strokeWidth),
    '--annotation-hit-width': `max(14px, ${toPdfScaledCssLength(entity.strokeWidth, 10)})`,
}));
</script>

<style scoped>
.pdf-annotation-editor-shape.is-original-appearance [data-annotation-visual] {
    visibility: hidden;
}
</style>
