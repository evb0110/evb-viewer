import type { IPdfPageRegion } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCanvasRenderer';

type TRegion = IPdfPageRegion;

export function intersects(a: TRegion, b: TRegion) {
    return a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1;
}

export function uncoveredRegions(wanted: TRegion, painted: readonly TRegion[]) {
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
            return next;
        }
        remaining = next;
    }
    return remaining;
}

/** The smallest single paint that fills all holes. Usually just one strip. */
export function missingRegion(wanted: TRegion, painted: readonly TRegion[]): TRegion | null {
    const remaining = uncoveredRegions(wanted, painted);
    return remaining.length
        ? remaining.reduce((a, b) => ({
              x0: Math.min(a.x0, b.x0),
              y0: Math.min(a.y0, b.y0),
              x1: Math.max(a.x1, b.x1),
              y1: Math.max(a.y1, b.y1),
          }))
        : null;
}

/**
 * A fully painted rectangle around this view. Exclude each gap on one
 * axis, so even a diagonal compositor scroll cannot expose a corner hole.
 */
export function coveredWindow(visible: TRegion, painted: readonly TRegion[]): TRegion | null {
    const window = { x0: 0, y0: 0, x1: 1, y1: 1 };
    const gaps = uncoveredRegions(window, painted);
    // Find the full vertical extent first. A hole above or below that band
    // must not hide an already painted strip to the left or right.
    for (const gap of gaps) {
        if (gap.x1 <= visible.x0 || gap.x0 >= visible.x1) {
            continue;
        }
        if (gap.y1 <= visible.y0) {
            window.y0 = Math.max(window.y0, gap.y1);
        } else if (gap.y0 >= visible.y1) {
            window.y1 = Math.min(window.y1, gap.y0);
        } else {
            return null;
        }
    }
    for (const gap of gaps) {
        if (gap.y1 <= window.y0 || gap.y0 >= window.y1) {
            continue;
        }
        if (gap.x1 <= visible.x0) {
            window.x0 = Math.max(window.x0, gap.x1);
        } else {
            window.x1 = Math.min(window.x1, gap.x0);
        }
    }
    return window;
}
