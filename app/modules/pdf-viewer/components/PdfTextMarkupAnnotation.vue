<template>
    <g
        class="pdf-annotation-editor-entity pdf-annotation-editor-text-markup"
        :class="{
            'is-selected': selected,
            'is-original-appearance': originalAppearance,
        }"
        :data-annotation-id="entity.identity.id"
        data-annotation-kind="text-markup"
        :data-markup-subtype="entity.subtype"
        :style="markupStyle"
    >
        <template
            v-for="(item, index) in quadVisuals"
            :key="`${entity.identity.id}-${index}`"
        >
            <rect
                data-annotation-hit-target
                :x="item.quad.left"
                :y="item.quad.top"
                :width="item.quad.width"
                :height="item.quad.height"
            />
            <path
                v-if="item.squigglePath !== null"
                data-annotation-visual
                :d="item.squigglePath"
            />
            <line
                v-else-if="item.line"
                data-annotation-visual
                v-bind="item.line"
            />
        </template>
        <Teleport
            v-if="entity.subtype === 'Highlight' && highlightPath"
            :to="highlightFillTarget"
            defer
        >
            <g
                class="pdf-annotation-editor-text-markup"
                :class="{ 'is-original-appearance': originalAppearance }"
                :style="markupStyle"
            >
                <path
                    data-annotation-visual
                    :d="highlightPath"
                    style="mix-blend-mode: multiply"
                />
            </g>
        </Teleport>
        <template v-if="entity.subtype === 'Highlight' && selected">
            <defs>
                <mask
                    :id="highlightOutlineMaskId"
                    maskUnits="userSpaceOnUse"
                    x="-1"
                    y="-1"
                    width="3"
                    height="3"
                >
                    <rect
                        x="-1"
                        y="-1"
                        width="3"
                        height="3"
                        fill="white"
                    />
                    <path
                        :d="ownHighlightPath"
                        fill="black"
                    />
                </mask>
            </defs>
            <path
                class="pdf-annotation-editor-highlight-outline"
                :d="ownHighlightPath"
                :mask="`url(#${highlightOutlineMaskId})`"
            />
        </template>
    </g>
</template>

<script setup lang="ts">
import type { ITextMarkupEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import type { IAnnotationMarkerRect } from '@app/types/annotations';
import type { IAnnotationPageDimensions } from '@app/modules/pdf-viewer/engine/annotation-editor-geometry/annotationEditorGeometry';
import { toPdfScaledCssLength } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
const {
    entity,
    selected,
    originalAppearance,
    pageSize,
    pageRotation = 0,
    highlightFillTarget,
    highlightPaintQuads,
} = defineProps<{
    entity: ITextMarkupEntity;
    selected: boolean;
    originalAppearance?: boolean;
    pageSize?: IAnnotationPageDimensions;
    pageRotation?: number;
    highlightFillTarget: string;
    highlightPaintQuads?: readonly IAnnotationMarkerRect[] | undefined;
}>();
// One nonzero-winding fill applies transparency once, including where text
// line boxes overlap. Hit targets still belong to each original annotation.
function highlightPathFor(quads: readonly IAnnotationMarkerRect[]) {
    return quads.map((quad) => `M${quad.left} ${quad.top}h${quad.width}v${quad.height}h${-quad.width}z`).join(' ');
}
const highlightPath = computed(() => highlightPathFor(highlightPaintQuads ?? entity.quadPoints));
const ownHighlightPath = computed(() => highlightPathFor(entity.quadPoints));
const highlightOutlineMaskId = useId();
function lineFor(quad: IAnnotationMarkerRect) {
    const fraction = entity.subtype === 'StrikeOut' ? 0.5 : 0.94;
    const rotation = pageRotation;
    const position = rotation === 90 || rotation === 180 ? 1 - fraction : fraction;
    return rotation % 180
        ? {
              x1: quad.left + quad.width * position,
              y1: quad.top,
              x2: quad.left + quad.width * position,
              y2: quad.top + quad.height,
          }
        : {
              x1: quad.left,
              y1: quad.top + quad.height * position,
              x2: quad.left + quad.width,
              y2: quad.top + quad.height * position,
          };
}
function squiggleFor(quad: IAnnotationMarkerRect) {
    const line = lineFor(quad);
    const page = pageSize ?? {
        width: 612,
        height: 792,
    };
    const dx = (line.x2 - line.x1) * page.width;
    const dy = (line.y2 - line.y1) * page.height;
    const length = Math.hypot(dx, dy);
    if (!length) {
        return '';
    }
    const steps = Math.max(2, Math.ceil(length / 2));
    return Array.from({ length: steps + 1 }, (_, index) => {
        const fraction = index / steps;
        const offset = index === 0 || index === steps ? 0 : index % 2 ? 0.8 : -0.8;
        const x = line.x1 + (dx * fraction - (dy / length) * offset) / page.width;
        const y = line.y1 + (dy * fraction + (dx / length) * offset) / page.height;
        return `${index ? 'L' : 'M'}${x} ${y}`;
    }).join(' ');
}

const quadVisuals = computed(() => {
    const subtype = entity.subtype;
    return entity.quadPoints.map((quad) => ({
        quad,
        squigglePath: subtype === 'Squiggly' ? squiggleFor(quad) : null,
        line: subtype !== 'Squiggly' && subtype !== 'Highlight' ? lineFor(quad) : null,
    }));
});

const markupStyle = computed(() => ({
    '--annotation-color': entity.color ?? 'var(--app-pdf-highlight-bg)',
    '--annotation-opacity': String(entity.opacity ?? 0.45),
    '--annotation-markup-stroke-width': toPdfScaledCssLength(1),
}));
</script>

<style scoped>
.pdf-annotation-editor-text-markup.is-original-appearance [data-annotation-visual] {
    visibility: hidden;
}
</style>
