import type { IPdfPageRegion } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer';

type TRegion = IPdfPageRegion;

export function intersects(a: TRegion, b: TRegion) {
    return a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1;
}

/**
 * Return the smallest single paint that fills all holes in a page-space
 * rectangle. A horizontal or vertical pan normally needs just one strip.
 * All cuts use edges of existing regions, already snapped to the page grid.
 */
export function missingRegion(wanted: TRegion, painted: readonly TRegion[]): TRegion | null {
    let remaining = [wanted];
    for (const rect of painted) {
        const next: TRegion[] = [];
        for (const part of remaining) {
            if (!intersects(part, rect)) {
                next.push(part);
                continue;
            }
            const x0 = Math.max(rect.x0, part.x0);
            const x1 = Math.min(rect.x1, part.x1);
            if (part.x0 < x0) {
                next.push({ ...part, x1: x0 });
            }
            if (part.x1 > x1) {
                next.push({ ...part, x0: x1 });
            }
            if (part.y0 < rect.y0) {
                next.push({ x0, x1, y0: part.y0, y1: rect.y0 });
            }
            if (part.y1 > rect.y1) {
                next.push({ x0, x1, y0: rect.y1, y1: part.y1 });
            }
        }
        if (!next.length) {
            return null;
        }
        remaining = next;
    }
    return remaining.reduce((a, b) => ({
        x0: Math.min(a.x0, b.x0),
        y0: Math.min(a.y0, b.y0),
        x1: Math.max(a.x1, b.x1),
        y1: Math.max(a.y1, b.y1),
    }));
}
