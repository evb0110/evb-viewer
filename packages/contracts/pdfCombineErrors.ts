import * as v from 'valibot';

const _PDF_COMBINE_CAPABILITY_ERROR_CODES = ['native-unavailable', 'native-failure'] as const;

export type TPdfCombineCapabilityErrorCode = (typeof _PDF_COMBINE_CAPABILITY_ERROR_CODES)[number];

export interface IPdfCombineCapabilityErrorOptions {
    cause?: unknown;
    operation?: string;
}

/**
 * A native-only combine could not complete. Callers may present this as a
 * capability problem, but must not retry it through the whole-document JS
 * fallback for a large input set.
 */
export class PdfCombineCapabilityError extends Error {
    public readonly code: TPdfCombineCapabilityErrorCode;
    public readonly operation: string | undefined;

    public constructor(code: TPdfCombineCapabilityErrorCode, message: string, options: IPdfCombineCapabilityErrorOptions = {}) {
        super(message, options);
        this.name = 'PdfCombineCapabilityError';
        this.code = code;
        this.operation = options.operation;
    }
}

export function isPdfCombineCapabilityError(error: unknown): error is PdfCombineCapabilityError {
    return error instanceof PdfCombineCapabilityError;
}

const COMBINE_INPUT_FAILURE_SCHEMA = v.object({
    input: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    name: v.pipe(v.string(), v.minLength(1)),
    page: v.nullable(v.pipe(v.number(), v.safeInteger(), v.minValue(1))),
    detail: v.string(),
});

const COMBINE_INPUT_FAILURE_PREFIX = 'EVB_COMBINE_INPUT\n';

/** The input and page a combine stopped at, carried by the native error message. */
export type ICombineInputFailure = v.InferOutput<typeof COMBINE_INPUT_FAILURE_SCHEMA>;

export function parseCombineInputFailure(message: string): ICombineInputFailure | null {
    if (!message.startsWith(COMBINE_INPUT_FAILURE_PREFIX)) {
        return null;
    }
    const parsed = v.safeParse(
        v.pipe(v.string(), v.parseJson(), COMBINE_INPUT_FAILURE_SCHEMA),
        message.slice(COMBINE_INPUT_FAILURE_PREFIX.length),
    );
    return parsed.success ? parsed.output : null;
}
