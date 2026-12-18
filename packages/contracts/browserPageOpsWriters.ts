import * as v from 'valibot';

const nonNegativeIntegerSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const positiveIntegerSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const finiteSchema = v.pipe(v.number(), v.finite());
const byteCountSchema = nonNegativeIntegerSchema;

/**
 * What `inspect-pdf-optimize` reports: where a PDF's bytes are and what its
 * images and pages are like, for choosing an Optimize preset. A stream shared
 * by several pages is counted once.
 */
export const INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA = v.object({
    format: v.literal('evb-pdf-inspect-optimize'),
    recommendedPreset: v.exactOptional(v.picklist(['lossless', 'highQuality', 'balancedScanned'])),
    pageCount: nonNegativeIntegerSchema,
    bytesBreakdown: v.object({
        jpegImages: byteCountSchema,
        flateOrRawImages: byteCountSchema,
        monochromeImages: byteCountSchema,
        otherImages: byteCountSchema,
        fonts: byteCountSchema,
        contentStreams: byteCountSchema,
        thumbnails: byteCountSchema,
        other: byteCountSchema,
    }),
    /** The walk stopped at a safety bound, so the counts cover part of the document. */
    isPartial: v.boolean(),
    imageSummary: v.object({
        imageCount: nonNegativeIntegerSchema,
        jpegCount: nonNegativeIntegerSchema,
        flateOrRawCount: nonNegativeIntegerSchema,
        monochromeCount: nonNegativeIntegerSchema,
        minDpi: v.nullable(finiteSchema),
        maxDpi: v.nullable(finiteSchema),
        medianDpi: v.nullable(finiteSchema),
    }),
    pageSummary: v.object({
        scannedEligiblePages: nonNegativeIntegerSchema,
        mixedPages: nonNegativeIntegerSchema,
        vectorOrTextOnlyPages: nonNegativeIntegerSchema,
    }),
    /** Representative 1-based page carrying the largest image bytes for visual preview. */
    samplePageNumber: v.optional(v.nullable(positiveIntegerSchema)),
});
export type IInspectPdfOptimizeReport = v.InferOutput<typeof INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA>;
