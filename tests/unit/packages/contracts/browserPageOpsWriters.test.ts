import {describe, expect, it} from 'vitest';
import * as v from 'valibot';
import {
    CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA,
    INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA,
    RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA,
    RECOMPRESS_IMAGES_REPORT_SCHEMA,
} from '@contracts/browserPageOpsWriters';

const inspectReport = {
    format: 'evb-pdf-inspect-optimize',
    pageCount: 3,
    bytesBreakdown: {
        jpegImages: 1000,
        flateOrRawImages: 200,
        monochromeImages: 0,
        otherImages: 0,
        fonts: 300,
        contentStreams: 50,
        thumbnails: 0,
        other: 25,
    },
    isPartial: false,
    imageSummary: {
        imageCount: 3,
        jpegCount: 2,
        flateOrRawCount: 1,
        monochromeCount: 0,
        minDpi: 150,
        maxDpi: 300.5,
        medianDpi: 200,
    },
    pageSummary: {
        scannedEligiblePages: 2,
        mixedPages: 1,
        vectorOrTextOnlyPages: 0,
    },
};

describe('inspect-pdf-optimize report', () => {
    it('reads the frozen report shape, with unknown DPIs as null', () => {
        expect(v.parse(INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, inspectReport)).toEqual(inspectReport);
        const noImages = {
            ...inspectReport,
            imageSummary: {
                ...inspectReport.imageSummary,
                imageCount: 0,
                minDpi: null,
                maxDpi: null,
                medianDpi: null,
            },
            isPartial: true,
        };
        expect(v.parse(INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, noImages)).toEqual(noImages);
        const withSample = {...inspectReport, samplePageNumber: 2};
        expect(v.parse(INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, withSample)).toEqual(withSample);
        expect(v.safeParse(INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, {...inspectReport, samplePageNumber: 0}).success).toBe(false);
    });

    it.each([
        {...inspectReport, format: 'evb-pdf-classify-page-images'},
        {...inspectReport, pageCount: -1},
        {...inspectReport, isPartial: 'no'},
        {...inspectReport, bytesBreakdown: {...inspectReport.bytesBreakdown, fonts: 1.5}},
        {...inspectReport, bytesBreakdown: {...inspectReport.bytesBreakdown, thumbnails: undefined}},
        {...inspectReport, imageSummary: {...inspectReport.imageSummary, medianDpi: Number.NaN}},
        {...inspectReport, pageSummary: {...inspectReport.pageSummary, mixedPages: -2}},
    ])('refuses a malformed report %#', (report) => {
        expect(v.safeParse(INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, report).success).toBe(false);
    });
});

describe('classify-page-images report', () => {
    it('reads reports with and without the source DPI and direct-recompress fields', () => {
        const report = {
            format: 'evb-pdf-classify-page-images',
            pageCount: 3,
            pages: [
                {pageNumber: 1, outcome: 'eligible'},
                {pageNumber: 2, outcome: 'eligible', sourceDpi: 299.5, directRecompressEligible: true},
                {pageNumber: 3, outcome: 'visible-text', sourceDpi: null, directRecompressEligible: false},
            ],
        };
        expect(v.parse(CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA, report)).toEqual(report);
    });

    it('refuses a non-finite source DPI or a non-boolean eligibility', () => {
        for (const page of [
            {pageNumber: 1, outcome: 'eligible', sourceDpi: Number.POSITIVE_INFINITY},
            {pageNumber: 1, outcome: 'eligible', directRecompressEligible: 'yes'},
        ]) {
            expect(
                v.safeParse(CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA, {
                    format: 'evb-pdf-classify-page-images',
                    pageCount: 1,
                    pages: [page],
                }).success,
            ).toBe(false);
        }
    });
});

describe('recompress-images instructions and report', () => {
    it('accepts the existing instructions unchanged', () => {
        const instructions = {targetDpi: 200, quality: 82, maxByteRatio: 0.9, skipPages: []};
        expect(v.parse(RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA, instructions)).toEqual(instructions);
    });

    it('accepts lossless, keep-resolution and grayscale instructions', () => {
        for (const instructions of [
            {maxByteRatio: 1, losslessOnly: true, stripThumbnails: true},
            {targetDpi: null, quality: 84, maxByteRatio: 0.9, recompressFlateImages: true},
            {targetDpi: 150, quality: 60, maxByteRatio: 0.9, colorMode: 'grayscale', skipPages: [2, 3]},
            {targetDpi: 300, imageScale: 0.75, maxByteRatio: 0.9, colorMode: 'original'},
        ]) {
            expect(v.parse(RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA, instructions)).toEqual(instructions);
        }
    });

    it.each([
        {maxByteRatio: 0.9, colorMode: 'blackAndWhite'},
        {maxByteRatio: 0.9, quality: 0},
        {maxByteRatio: 0.9, quality: 82.5},
        {maxByteRatio: 0.9, losslessOnly: 'true'},
        {maxByteRatio: 0.9, targetDpi: Number.NaN},
        {maxByteRatio: 0.9, imageScale: 0.1},
        {maxByteRatio: 0.9, imageScale: 1.5},
        {quality: 82},
        {maxByteRatio: 0.9, unexpected: true},
    ])('refuses malformed instructions %#', (instructions) => {
        expect(v.safeParse(RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA, instructions).success).toBe(false);
    });

    it('reads reports with and without a summary', () => {
        const report = {
            format: 'evb-pdf-recompress-images',
            images: [{objectNumber: 4, outcome: 'recompressed', sourceBytes: 1000, recompressedBytes: 600}],
            pages: [1],
        };
        expect(v.parse(RECOMPRESS_IMAGES_REPORT_SCHEMA, report)).toEqual(report);
        const summary = {
            jpegRecompressed: 1,
            flateConverted: 0,
            losslessJpegStripped: 2,
            losslessBilevelReencoded: 3,
            thumbnailsStripped: 4,
            notSmaller: 5,
            unsupported: 6,
        };
        expect(v.parse(RECOMPRESS_IMAGES_REPORT_SCHEMA, {...report, summary})).toEqual({...report, summary});
        expect(v.safeParse(RECOMPRESS_IMAGES_REPORT_SCHEMA, {...report, summary: {...summary, notSmaller: -1}}).success).toBe(false);
        expect(
            v.safeParse(RECOMPRESS_IMAGES_REPORT_SCHEMA, {
                ...report,
                summary: {...summary, thumbnailsStripped: undefined},
            }).success,
        ).toBe(false);
    });
});
