import * as v from 'valibot';
import { PDF_PAGE_IMAGE_FIELDS, PDF_PAGE_IMAGE_MAX_PIXELS } from '@contracts/pdfPageImage';

const scalar = v.pipe(v.number(), v.finite());
const alpha = v.pipe(scalar, v.minValue(0), v.maxValue(1));
const channel = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(255));
const color = v.tuple([channel, channel, channel]);
const matrix = v.tuple([scalar, scalar, scalar, scalar, scalar, scalar]);
const winding = v.picklist(['evenodd', 'nonzero']);
const blendMode = v.picklist([
    'source-over',
    'multiply',
    'screen',
    'overlay',
    'darken',
    'lighten',
    'color-dodge',
    'color-burn',
    'hard-light',
    'soft-light',
    'difference',
    'exclusion',
]);
const arities = [2, 2, 6, 4, 0, 4] as const;

const path = v.pipe(
    v.object({
        ops: v.array(v.picklist([0, 1, 2, 3, 4, 5])),
        coords: v.array(scalar),
    }),
    v.check(({ ops, coords }) => ops.reduce<number>((sum, verb) => sum + arities[verb], 0) === coords.length),
);

const command = v.variant('op', [
    v.object({
        op: v.literal('image'),
        ...PDF_PAGE_IMAGE_FIELDS,
        matrix,
        interpolate: v.optional(v.boolean()),
        mask: v.optional(v.boolean()),
    }),
    v.object({ op: v.literal('defineGlyph'), path }),
    v.object({
        op: v.literal('drawGlyph'),
        index: v.pipe(v.number(), v.integer(), v.minValue(0)),
        matrix,
    }),
    v.object({ op: v.literal('save') }),
    v.object({ op: v.literal('restore') }),
    v.object({ op: v.literal('setFillColor'), rgb: color }),
    v.object({ op: v.literal('setStrokeColor'), rgb: color }),
    v.object({ op: v.literal('setFillAlpha'), alpha }),
    v.object({ op: v.literal('setStrokeAlpha'), alpha }),
    v.object({ op: v.literal('setBlendMode'), mode: blendMode }),
    v.object({ op: v.literal('setLineWidth'), width: v.pipe(scalar, v.minValue(0)) }),
    v.object({ op: v.literal('setLineCap'), cap: v.picklist(['butt', 'round', 'square']) }),
    v.object({ op: v.literal('setLineJoin'), join: v.picklist(['bevel', 'round', 'miter']) }),
    v.object({ op: v.literal('setMiterLimit'), limit: v.pipe(scalar, v.gtValue(0)) }),
    v.object({ op: v.literal('setLineDash'), array: v.pipe(v.array(v.pipe(scalar, v.minValue(0))), v.maxLength(256)), phase: scalar }),
    v.object({
        op: v.literal('paint'),
        path,
        fill: v.optional(winding),
        stroke: v.optional(v.boolean()),
        strokeMatrix: v.optional(v.tuple([scalar, scalar, scalar, scalar])),
        clip: v.optional(winding),
    }),
]);

export type TPdfPageImageCommand = Extract<v.InferOutput<typeof command>, { op: 'image' }>;
export const PDF_PAGE_DISPLAY_LIST_SCHEMA = v.pipe(
    v.array(command),
    v.check((commands) => {
        let depth = 0;
        let glyphCount = 0;
        let imagePixels = 0;
        const images = new Map<string, TPdfPageImageCommand>();
        for (const entry of commands) {
            if (entry.op === 'image') {
                const previous = images.get(entry.resource);
                if (previous) {
                    if (previous.width !== entry.width || previous.height !== entry.height || previous.mask !== entry.mask) {
                        return false;
                    }
                } else {
                    images.set(entry.resource, entry);
                    imagePixels += entry.width * entry.height;
                    if (imagePixels > PDF_PAGE_IMAGE_MAX_PIXELS) {
                        return false;
                    }
                }
            }
            if (entry.op === 'defineGlyph') {
                glyphCount++;
            }
            if (entry.op === 'drawGlyph' && entry.index >= glyphCount) {
                return false;
            }
            if (entry.op === 'save' && ++depth > 256) {
                return false;
            }
            if (entry.op === 'restore' && --depth < 0) {
                return false;
            }
        }
        return depth === 0;
    }),
);
export type TPdfPageDisplayList = v.InferOutput<typeof PDF_PAGE_DISPLAY_LIST_SCHEMA>;
