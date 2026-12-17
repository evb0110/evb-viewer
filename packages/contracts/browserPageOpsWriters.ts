import * as v from 'valibot';

/*
 * Instructions and reports of the page-ops writers that desktop runs as
 * `split-pages`, `overlay-text`, `recompress-images` and `replace-page-images`.
 * The browser sends the same JSON the CLI reads from `--instructions-file`;
 * the Rust writer validates it as it validates the file, so instructions keep
 * every field for it to judge. A report is the JSON line the CLI prints on
 * success.
 */

const nonNegativeIntegerSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const positiveIntegerSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const finiteSchema = v.pipe(v.number(), v.finite());
const rectSchema = v.strictObject({
    x: finiteSchema,
    y: finiteSchema,
    width: finiteSchema,
    height: finiteSchema,
});
const matrixSchema = v.tuple([finiteSchema, finiteSchema, finiteSchema, finiteSchema, finiteSchema, finiteSchema]);
const provenanceStampHexSchema = v.optional(v.pipe(v.string(), v.regex(/^(?:[0-9a-f]{2})+$/)));

export const SPLIT_PAGES_INSTRUCTIONS_SCHEMA = v.strictObject({
    pages: v.pipe(
        v.array(
            v.strictObject({
                sourcePageIndex: nonNegativeIntegerSchema,
                rotationQuarterTurns: v.pipe(v.number(), v.safeInteger()),
                outputs: v.array(
                    v.strictObject({
                        cropRect: rectSchema,
                        contentTransform: v.optional(
                            v.strictObject({
                                scale: finiteSchema,
                                translateX: finiteSchema,
                                translateY: finiteSchema,
                            }),
                        ),
                        /** The part of the source page the output owns, in unrotated source user space. */
                        sourceClipRect: v.optional(rectSchema),
                    }),
                ),
            }),
        ),
        v.minLength(1),
    ),
    provenanceStampHex: provenanceStampHexSchema,
    /** `assembly` carries navigation, labels and page dependencies; omitted, the split keeps the source catalog. */
    catalog: v.optional(v.picklist(['source', 'assembly'])),
});
export type ISplitPagesInstructions = v.InferOutput<typeof SPLIT_PAGES_INSTRUCTIONS_SCHEMA>;

export const OVERLAY_TEXT_INSTRUCTIONS_SCHEMA = v.strictObject({
    pages: v.pipe(
        v.array(
            v.strictObject({
                sourcePageIndex: nonNegativeIntegerSchema,
                outputPageIndex: nonNegativeIntegerSchema,
                /** PDF `cm` operands mapping source-page user space into output-page user space. */
                matrix: matrixSchema,
                sourceRegion: v.optional(
                    v.strictObject({
                        rect: rectSchema,
                        matrix: matrixSchema,
                    }),
                ),
                filterToOutputPage: v.optional(v.boolean()),
                normalizeGreekMicroSign: v.optional(v.boolean()),
                linkOnly: v.optional(v.boolean()),
                unmappedGeometry: v.optional(v.boolean()),
            }),
        ),
        v.minLength(1),
    ),
    provenanceStampHex: provenanceStampHexSchema,
});
export type IOverlayTextInstructions = v.InferOutput<typeof OVERLAY_TEXT_INSTRUCTIONS_SCHEMA>;

export const RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA = v.strictObject({
    /** Largest DPI an image keeps at the largest size a page shows it; null or omitted keeps every image's pixels. */
    targetDpi: v.optional(v.nullable(finiteSchema)),
    /** JPEG quality; the writer's default when omitted, unused by a lossless pass. */
    quality: v.optional(v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(100))),
    /** A replacement is kept only at `sourceBytes * maxByteRatio` or fewer bytes; a lossless pass passes 1 and keeps only smaller ones. */
    maxByteRatio: finiteSchema,
    skipPages: v.optional(v.array(positiveIntegerSchema)),
    /** `grayscale` stores color images as one gray channel. */
    colorMode: v.optional(v.picklist(['original', 'grayscale'])),
    /** Also re-encode unmasked 8-bit RGB or gray Flate and raw images as JPEG. */
    recompressFlateImages: v.optional(v.boolean()),
    /** Change no pixel: strip JPEG metadata and re-encode one-bit images as JBIG2 or CCITT Group 4. */
    losslessOnly: v.optional(v.boolean()),
    /** Uniform pixel downscale factor in `[0.25, 1]`, applied via `min(dpiScale, imageScale)`. */
    imageScale: v.optional(v.pipe(v.number(), v.finite(), v.minValue(0.25), v.maxValue(1))),
    /** Remove pages' `/Thumb` thumbnails. */
    stripThumbnails: v.optional(v.boolean()),
    /** Remove PDF/A identification claims from catalog `/Metadata` XMP. */
    stripPdfa: v.optional(v.boolean()),
});
export type IRecompressImagesInstructions = v.InferOutput<typeof RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA>;

export const REPLACE_PAGE_IMAGES_INSTRUCTIONS_SCHEMA = v.strictObject({
    pages: v.array(
        v.strictObject({
            pageNumber: positiveIntegerSchema,
            /** Index of the replacement PDF in the request's `replacementPdfs`. */
            replacement: nonNegativeIntegerSchema,
            replacementPageNumber: positiveIntegerSchema,
        }),
    ),
    maxByteRatio: finiteSchema,
});
export type IReplacePageImagesInstructions = v.InferOutput<typeof REPLACE_PAGE_IMAGES_INSTRUCTIONS_SCHEMA>;

/** What `split-pages` and `overlay-text` print; scan cleanup reads the same line on desktop. */
/**
 * A document-wide loss result: a dropped tag tree, and the one-based source
 * pages whose text an overlay could not place on some output page.
 */
export const SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA = v.object({
    accessibilityTagsRemoved: v.optional(v.boolean()),
    textOmittedSourcePages: v.optional(v.array(v.pipe(v.number(), v.safeInteger(), v.minValue(1))), []),
});

const byteCountSchema = nonNegativeIntegerSchema;

export const RECOMPRESS_IMAGES_REPORT_SCHEMA = v.object({
    format: v.literal('evb-pdf-recompress-images'),
    images: v.array(
        v.object({
            objectNumber: positiveIntegerSchema,
            outcome: v.picklist(['recompressed', 'not-smaller', 'unsupported']),
            sourceBytes: byteCountSchema,
            recompressedBytes: byteCountSchema,
        }),
    ),
    /** Pages whose images were recompressed. */
    pages: v.array(positiveIntegerSchema),
    /** How many images each kind of rewrite changed, and how many were left as they were. */
    summary: v.optional(
        v.object({
            jpegRecompressed: nonNegativeIntegerSchema,
            flateConverted: nonNegativeIntegerSchema,
            losslessJpegStripped: nonNegativeIntegerSchema,
            losslessBilevelReencoded: nonNegativeIntegerSchema,
            thumbnailsStripped: nonNegativeIntegerSchema,
            notSmaller: nonNegativeIntegerSchema,
            unsupported: nonNegativeIntegerSchema,
        }),
    ),
});

const SOURCE_ONLY_REPLACE_PAGE_OUTCOMES = [
    'no-images',
    'visible-text',
    'visible-drawing',
    'form-xobject',
    'unsupported-text',
    'tagged-content',
    'optional-content',
] as const;

export const CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA = v.object({
    format: v.literal('evb-pdf-classify-page-images'),
    pageCount: nonNegativeIntegerSchema,
    pages: v.array(
        v.object({
            pageNumber: positiveIntegerSchema,
            outcome: v.picklist(['eligible', ...SOURCE_ONLY_REPLACE_PAGE_OUTCOMES]),
            /** The lowest physical DPI the page's images are painted at, from the painted CTM and `/UserUnit`; null when unknown. */
            sourceDpi: v.optional(v.nullable(finiteSchema)),
            /**
             * The page paints one unclipped, unmasked image that `recompress-images`
             * admits, so recompressing that image replaces rendering the page.
             */
            directRecompressEligible: v.optional(v.boolean()),
        }),
    ),
});
export type IClassifyPageImagesReport = v.InferOutput<typeof CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA>;

/**
 * What `inspect-pdf-optimize` prints: where a PDF's bytes are and what its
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

export const REPLACE_PAGE_IMAGES_REPORT_SCHEMA = v.object({
    format: v.literal('evb-pdf-replace-page-images'),
    pages: v.array(
        v.object({
            pageNumber: positiveIntegerSchema,
            outcome: v.picklist(['replaced', 'not-smaller', ...SOURCE_ONLY_REPLACE_PAGE_OUTCOMES]),
            sourceBytes: byteCountSchema,
            replacementBytes: byteCountSchema,
        }),
    ),
});
