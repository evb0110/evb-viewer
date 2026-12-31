import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import * as v from 'valibot';
import { describe, expect, it } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import { resolveCurrentSpreadBaseWidth } from '@app/modules/document-viewer/layout/resolveCurrentSpreadBaseWidth';
import { resolvePdfFitWidthDimensions } from '@app/modules/document-viewer/layout/resolvePdfFitWidthDimensions';
import { clampDocumentFitScale } from '@app/modules/document-viewer/zoomPolicy';

const FitWidthCaseSchema = v.object({
    name: v.optional(v.string()),
    viewMode: v.picklist(['single', 'facing', 'facing-first-single']),
    continuousScroll: v.boolean(),
    page: v.pipe(v.number(), v.integer(), v.minValue(1)),
    rawWidth: v.number(),
    pages: v.array(v.object({ width: v.number(), height: v.number() })),
    fitWidth: v.number(),
});

const FitWidthFixtureSchema = v.object({
    fits: v.array(FitWidthCaseSchema),
});

function loadFitWidthCases(relativePath: string) {
    const raw: unknown = JSON.parse(readFileSync(resolve(process.cwd(), relativePath), 'utf8'));
    return v.parse(FitWidthFixtureSchema, raw).fits;
}

function evaluateFitWidthScale(testCase: v.InferOutput<typeof FitWidthCaseSchema>) {
    const page = requirePageNumber(testCase.page, testCase.pages.length);
    const currentWidth = resolveCurrentSpreadBaseWidth(testCase.pages, testCase.viewMode, testCase.pages.length, page) ?? 0;
    const dimensions = resolvePdfFitWidthDimensions({
        metrics: testCase.pages,
        rawSize: testCase.rawWidth,
        page,
        currentWidth,
        viewMode: testCase.viewMode,
        totalPages: testCase.pages.length,
        continuousScroll: testCase.continuousScroll,
    });
    return dimensions.availableSize > 0 && dimensions.baseDimension > 0
        ? clampDocumentFitScale(dimensions.availableSize / dimensions.baseDimension)
        : 1;
}

describe('resolvePdfFitWidthDimensions', () => {
    it('matches the shared D48 outlier golden cases used by desktop', () => {
        const cases = loadFitWidthCases('desktop/tests/fixtures/fit-width-golden.json');
        expect(cases).toHaveLength(5);
        for (const testCase of cases) {
            expect(evaluateFitWidthScale(testCase), testCase.name).toBeCloseTo(testCase.fitWidth, 6);
        }
    });

    it('reproduces all 108 facing golden fit-width cases', () => {
        const cases = loadFitWidthCases('desktop/tests/fixtures/viewport-geometry-facing.json');
        expect(cases).toHaveLength(108);
        for (const testCase of cases) {
            expect(evaluateFitWidthScale(testCase), JSON.stringify(testCase)).toBeCloseTo(testCase.fitWidth, 6);
        }
    });
});
