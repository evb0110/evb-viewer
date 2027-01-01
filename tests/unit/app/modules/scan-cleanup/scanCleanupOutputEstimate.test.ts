import { describe, expect, it } from 'vitest';
import type { TScanCleanupLayoutClassification, TScanCleanupPageLayoutOverride } from '@contracts/scan-cleanup/domain';
import { createScanCleanupPageOverride, getScanCleanupPageOverrideDefaults } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { estimateScanCleanupOutputPages } from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import sharedCases from '../../../../../native/protocol-fixtures/scan-output-halves.json';

describe('Scan Cleanup output estimate', () => {
    it('stays an estimate while a page that differs from a fixed Copy to All default has no verdict', () => {
        const defaults = getScanCleanupPageOverrideDefaults({});
        const options = {
            layoutMode: 'auto' as const,
            pageOverrideDefaults: { ...defaults, layoutOverride: 'spread' as const },
            pageOverrides: { 2: { ...defaults, layoutOverride: 'auto' as const } },
        };
        expect(estimateScanCleanupOutputPages(3, options, new Map())).toEqual({ exact: false, maySplit: true, outputPages: 5 });
        expect(estimateScanCleanupOutputPages(3, options, new Map([[2, 'two-page-spread' as const]]))).toEqual({
            exact: true,
            maySplit: true,
            outputPages: 6,
        });
    });

    it.each(sharedCases)('counts the pages the engine makes: $name', ({ classification, cut, halves, layoutMode, layoutOverride }) => {
        const page = createScanCleanupPageOverride({
            layoutOverride: layoutOverride as TScanCleanupPageLayoutOverride,
            manualSplit: cut === null ? null : { rotationDegrees: 0, xNormalized: cut },
        });
        const verdicts = new Map(classification === null ? [] : [[1, classification as TScanCleanupLayoutClassification]]);
        const mode = { layoutMode: layoutMode as 'auto' | 'force-single' | 'force-two-page' };
        const expected = {
            exact: halves !== null,
            maySplit: halves === null || halves.length > 1,
            outputPages: halves?.length ?? 1,
        };
        // As a choice for this page, and as the same choice for all pages.
        expect(estimateScanCleanupOutputPages(1, { ...mode, pageOverrides: { 1: page } }, verdicts)).toEqual(expected);
        expect(estimateScanCleanupOutputPages(1, { ...mode, pageOverrideDefaults: page, pageOverrides: {} }, verdicts)).toEqual(expected);
    });

    it('has nothing to order when the only two-page sheet is left out', () => {
        const options = { layoutMode: 'auto' as const, pageOverrides: { 1: createScanCleanupPageOverride({ excluded: true }) } };
        const verdicts = new Map([
            [1, 'two-page-spread' as const],
            [2, 'single-uncut-page' as const],
        ]);
        expect(estimateScanCleanupOutputPages(2, options, verdicts)).toEqual({ exact: true, maySplit: false, outputPages: 1 });
    });
});
