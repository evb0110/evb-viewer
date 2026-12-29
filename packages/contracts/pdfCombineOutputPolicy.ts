import { NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';
import { findSerializableErrorEnvelope, SerializableError } from '@contracts/serializableError';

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

export function normalizePdfCombineOutputLimit(value: number | undefined) {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 1
        ? Math.min(value, PDF_COMBINE_MAX_OUTPUT_BYTES)
        : PDF_COMBINE_MAX_OUTPUT_BYTES;
}

/**
 * A combine refused by a size limit. Byte-returning callers report the shared
 * cap; a file-backed caller passes the native reason, since its refusal comes
 * from a page, pixel or output ceiling rather than from that cap.
 */
export function createPdfCombineOutputTooLargeError(
    message = `Combined PDF output is too large to return safely (shared ${PDF_COMBINE_MAX_OUTPUT_BYTES / (1024 * 1024)}MiB PDF combine cap)`,
) {
    return new SerializableError({
        code: PDF_COMBINE_OUTPUT_POLICY.tooLargeCode,
        message,
    });
}

export function isPdfCombineOutputTooLargeError(error: unknown) {
    const envelope = findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA);
    return envelope?.code === PDF_COMBINE_OUTPUT_POLICY.tooLargeCode;
}
