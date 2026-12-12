import { clamp } from 'es-toolkit/math';

/** Space the Copied badge keeps from the overlay's edges. */
export const SNIP_BADGE_EDGE_MARGIN_PX = 8;

/**
 * The badge is centred on its x, so clamping only that point lets half of a
 * badge near an edge hang outside the overlay, which clips it. Keep the whole
 * measured badge inside; a badge wider than the room left centres in the
 * overlay (its width is capped to the overlay in CSS).
 */
export function clampSnipBadgeCenterX(centerX: number, badgeWidth: number, overlayWidth: number) {
    const halfWidth = Math.max(0, badgeWidth) / 2;
    const min = SNIP_BADGE_EDGE_MARGIN_PX + halfWidth;
    const max = overlayWidth - SNIP_BADGE_EDGE_MARGIN_PX - halfWidth;
    return max >= min ? clamp(centerX, min, max) : overlayWidth / 2;
}
