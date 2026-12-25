import { describe, expect, it } from 'vitest';
import { getScanCleanupPageOverrideDefaults } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { estimateScanCleanupOutputPages } from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';

describe('Scan Cleanup output estimate', () => {
    it('stays an estimate while a page that differs from a fixed Copy to All default has no verdict', () => {
        const defaults = getScanCleanupPageOverrideDefaults({});
        const options = {
            layoutMode: 'auto' as const,
            pageOverrideDefaults: { ...defaults, layoutOverride: 'spread' as const },
            pageOverrides: { 2: { ...defaults, layoutOverride: 'auto' as const } },
        };
        expect(estimateScanCleanupOutputPages(3, options, new Map())).toEqual({ exact: false, outputPages: 5 });
        expect(estimateScanCleanupOutputPages(3, options, new Map([[2, 'two-page-spread' as const]]))).toEqual({
            exact: true,
            outputPages: 6,
        });
    });
});
