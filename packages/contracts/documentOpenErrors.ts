import * as v from 'valibot';

/**
 * Why an open was refused, for the renderer to localize. `fileName` is the
 * chosen file's base name, unknown to a refused picker open.
 */
export const DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA = v.object({
    code: v.picklist([
        'source-changed',
        'invalid-pdf',
        'empty-pdf',
        'no-pages',
        'not-found',
        'invalid-djvu',
        'not-djvu',
        'djvu-components-required',
        'djvu-raster-limit',
        'browser-byte-limit',
        'unsupported-file-type',
    ]),
    message: v.string(),
    fileName: v.optional(v.string()),
    detectedFormat: v.optional(v.picklist(['html', 'pdf', 'zip', 'empty', 'unknown'])),
    maxBytes: v.optional(v.pipe(v.number(), v.safeInteger(), v.minValue(1))),
});

export type TDocumentOpenErrorEnvelope = v.InferOutput<typeof DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA>;
export type TDocumentOpenErrorCode = TDocumentOpenErrorEnvelope['code'];

/** A main-process open refusal whose code crosses IPC for the renderer to localize. */
export class DocumentOpenRefusalError extends Error {
    readonly code: TDocumentOpenErrorCode;
    readonly fileName: string | undefined;

    constructor(
        code: TDocumentOpenErrorCode,
        message: string,
        options: {
            cause?: unknown;
            fileName?: string;
        } = {},
    ) {
        const { fileName, ...errorOptions } = options;
        super(message, errorOptions);
        this.name = 'DocumentOpenRefusalError';
        this.code = code;
        this.fileName = fileName;
    }
}
