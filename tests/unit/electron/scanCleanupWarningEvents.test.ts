import { requirePageNumber } from '@contracts/pageNumbers';
import {
    describeScanCleanupNativeWarnings,
    formatScanCleanupWarningEvent,
    toScanCleanupDpiThousandths,
} from '@evb/scan-cleanup/core/policy/scanCleanupWarningEvents';
import { describe, expect, it } from 'vitest';

describe('scan cleanup warning events', () => {
    it('spells the digits its producer quantized rather than rounding a float itself', () => {
        // Both values are exact halves at the precision their sentence shows.
        // The sidecar resolved such a half to the even digit; a formatter
        // handed the raw float would resolve it away from zero instead, so the
        // same measurement would read differently depending on the language.
        expect((875.0625).toFixed(3)).toBe('875.063');
        expect((12.25).toFixed(1)).toBe('12.3');
        expect(
            formatScanCleanupWarningEvent({
                code: 'render-dpi-limited',
                appliedDpiThousandths: 875_062,
                requestedDpiThousandths: 1_200_000,
            }),
        ).toBe('Requested render DPI 1200.000 was limited to 875.062 by native raster safety limits');
        expect(
            formatScanCleanupWarningEvent({
                code: 'matched-canvas-paper-downscaled',
                unit: 'px',
                scalePercentTenths: 122,
                documentCanvasWidth: 50,
                documentCanvasHeight: 100,
            }),
        ).toContain("at 12.2% of the document's scale");
        // Fixed point is digits, not arithmetic: a value below one quantum
        // keeps its leading zeroes and a whole value keeps its trailing ones.
        expect(
            formatScanCleanupWarningEvent({
                code: 'render-dpi-limited',
                appliedDpiThousandths: 5,
                requestedDpiThousandths: 300_000,
            }),
        ).toBe('Requested render DPI 300.000 was limited to 0.005 by native raster safety limits');
        expect(
            formatScanCleanupWarningEvent({
                code: 'matched-canvas-paper-downscaled',
                unit: 'px',
                scalePercentTenths: 0,
                documentCanvasWidth: 50,
                documentCanvasHeight: 100,
            }),
        ).toContain("at 0.0% of the document's scale");
    });

    it("spells a capped page's DPI from the digits its producer quantized", () => {
        // A page's planned resolution is a measurement against its own
        // rectangle, not a whole number, and the raw float reached the sentence
        // as JavaScript's full expansion of it.
        expect(String(296.999_999_999_999_94)).toBe('296.99999999999994');
        expect(toScanCleanupDpiThousandths(296.999_999_999_999_94)).toBe(297_000);
        expect(
            formatScanCleanupWarningEvent({
                code: 'matched-canvas-page-dpi-capped',
                pageNumber: requirePageNumber(4),
                appliedDpiThousandths: toScanCleanupDpiThousandths(200),
                requestedDpiThousandths: toScanCleanupDpiThousandths(296.999_999_999_999_94),
            }),
        ).toBe('Matched page size capped page 4 at 200.000 DPI from 297.000 DPI to keep its ' + 'uniform canvas inside cleanup guardrails');
        // A resolution that really is fractional keeps every digit the
        // sentence shows, and fixed point stays digits rather than arithmetic.
        expect(toScanCleanupDpiThousandths(216.875)).toBe(216_875);
        expect(
            formatScanCleanupWarningEvent({
                code: 'matched-canvas-page-dpi-capped',
                pageNumber: requirePageNumber(1),
                appliedDpiThousandths: 1,
                requestedDpiThousandths: 216_875,
            }),
        ).toBe('Matched page size capped page 1 at 0.001 DPI from 216.875 DPI to keep its ' + 'uniform canvas inside cleanup guardrails');
        // The same exact half the sidecar's own quantizer resolves to the even
        // digit: the producer decides it, so the formatter cannot resolve it
        // the other way.
        expect((875.062_5).toFixed(3)).toBe('875.063');
        expect(
            formatScanCleanupWarningEvent({
                code: 'matched-canvas-page-dpi-capped',
                pageNumber: requirePageNumber(2),
                appliedDpiThousandths: 875_062,
                requestedDpiThousandths: 1_200_000,
            }),
        ).toBe(
            'Matched page size capped page 2 at 875.062 DPI from 1200.000 DPI to keep its ' + 'uniform canvas inside cleanup guardrails',
        );
    });

    it('reports structured conditions before unstructured native diagnostics', () => {
        expect(
            describeScanCleanupNativeWarnings(
                {
                    warnings: ['Content crop was skipped because no content box was detected'],
                    warningEvents: [{ code: 'matched-canvas-margins-reduced' }],
                },
                2,
            ),
        ).toEqual([
            'Page 2: Matched page size reduced requested margins because they leave no drawable canvas',
            'Page 2: Content crop was skipped because no content box was detected',
        ]);
        expect(describeScanCleanupNativeWarnings({})).toEqual([]);
    });
});
