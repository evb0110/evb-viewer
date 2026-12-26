import { describe, expect, it } from 'vitest';
import { SCAN_CLEANUP_STREAMING_BATCH_PAGES } from '@contracts/scan-cleanup/inputLimits';
import { createScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import type { TScanCleanupLayoutClassification } from '@contracts/scan-cleanup/domain';
import { scanCleanupReadingOrderApplies } from '@app/modules/scan-cleanup/runtime/scanCleanupReadingOrderApplies';

const auto = {
    layoutMode: 'auto',
    pageOverrideDefaults: createScanCleanupPageOverride(),
    pageOverrides: {},
} as const;
const verdicts = (...layouts: TScanCleanupLayoutClassification[]) => new Map(layouts.map((layout, index) => [index + 1, layout]));

describe('scanCleanupReadingOrderApplies', () => {
    it('stays away while a detection without spreads reports page by page', () => {
        const shown = [verdicts(), verdicts('single-uncut-page'), verdicts('single-uncut-page', 'single-uncut-page')].map((layoutByPage) =>
            scanCleanupReadingOrderApplies(auto, { layoutByPage, settled: false, totalPages: 2 }),
        );
        expect(shown).toEqual([false, false, false]);
    });

    it('shows from the first spread on', () => {
        const layoutByPage = verdicts('single-uncut-page', 'two-page-spread');
        expect(scanCleanupReadingOrderApplies(auto, { layoutByPage, settled: false, totalPages: 9 })).toBe(true);
    });

    it('shows when detection ended without a verdict for every page', () => {
        const layoutByPage = verdicts('single-uncut-page');
        expect(scanCleanupReadingOrderApplies(auto, { layoutByPage, settled: true, totalPages: 2 })).toBe(true);
    });

    it('stays in a large document while a changed margin measures it again', () => {
        const layoutByPage = verdicts('single-uncut-page');
        const totalPages = SCAN_CLEANUP_STREAMING_BATCH_PAGES + 1;
        const shown = [true, false].map((settled) => scanCleanupReadingOrderApplies(auto, { layoutByPage, settled, totalPages }));
        expect(shown).toEqual([true, true]);
    });

    it('asks about an unreported page only when that page is on Auto', () => {
        const evidence = { layoutByPage: verdicts('single-uncut-page'), settled: true, totalPages: 2 };
        const single = { ...auto, pageOverrideDefaults: createScanCleanupPageOverride({ layoutOverride: 'single' }) };
        expect(scanCleanupReadingOrderApplies(single, evidence)).toBe(false);
        const pageOverrides = { 2: createScanCleanupPageOverride({ layoutOverride: 'auto' }) };
        expect(scanCleanupReadingOrderApplies({ ...single, pageOverrides }, evidence)).toBe(true);
    });
});
