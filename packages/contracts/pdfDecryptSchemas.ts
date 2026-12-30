import * as v from 'valibot';

/** Leave room for the newline used to preserve passwords ending in a newline. */
export const PDF_DECRYPT_PASSWORD_MAX_BYTES = 4 * 1024 - 1;

export const PDF_DECRYPT_OUTCOMES = ['opened', 'rewritten', 'needs-password', 'unsupported-encryption'] as const;

export const PDF_DECRYPT_PASSWORD_SCHEMA = v.pipe(
    v.string(),
    v.check((value) => new TextEncoder().encode(value).byteLength <= PDF_DECRYPT_PASSWORD_MAX_BYTES),
);
export const PDF_DECRYPT_OUTCOME_SCHEMA = v.picklist(PDF_DECRYPT_OUTCOMES);

export type TPdfDecryptOutcome = v.InferOutput<typeof PDF_DECRYPT_OUTCOME_SCHEMA>;
export type TPdfDecryptFailureOutcome = Extract<TPdfDecryptOutcome, 'needs-password' | 'unsupported-encryption'>;

export const isPdfDecryptPassword = (value: unknown): value is string => v.is(PDF_DECRYPT_PASSWORD_SCHEMA, value);
