/**
 * The maximum number of bytes returned across the native IPC boundary.
 * In-process WASM and validated file-backed output use their own allocations
 * instead of this serialized-value budget.
 */
export const PDF_COMBINE_OUTPUT_POLICY = Object.freeze({
    maxBytes: 16 * 1024 * 1024,
    tooLargeCode: 'too-large',
});

export const PDF_COMBINE_MAX_OUTPUT_BYTES = PDF_COMBINE_OUTPUT_POLICY.maxBytes;

/** Target width in PDF points (210 mm, A4 width) for image pages when matching Combine image page widths. */
export const PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS = 595.276;
