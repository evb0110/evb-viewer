import { describe, expect, it } from 'vitest';
import { clampSnipBadgeCenterX, SNIP_BADGE_EDGE_MARGIN_PX } from '@app/modules/pdf-viewer/engine/pdf-region-capture/clampSnipBadgeCenterX';

describe('clampSnipBadgeCenterX', () => {
    it.each([
        ['left', 2, SNIP_BADGE_EDGE_MARGIN_PX + 60],
        ['middle', 200, 200],
        ['right', 398, 400 - SNIP_BADGE_EDGE_MARGIN_PX - 60],
    ])('keeps a 120 px badge whole near the %s edge', (_edge, centerX, expected) => {
        expect(clampSnipBadgeCenterX(centerX, 120, 400)).toBe(expected);
    });

    it('centres a badge wider than the room the overlay leaves', () => {
        expect(clampSnipBadgeCenterX(10, 500, 400)).toBe(200);
    });
});
