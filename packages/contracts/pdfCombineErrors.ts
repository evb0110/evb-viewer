import { isRecord } from '@contracts/runtimeGuards';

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

/** Input attribution carried by the existing native error message, not by the progress counter. */
export interface ICombineInputFailure {
    input: number;
    name: string;
    page: number | null;
    detail: string;
}

export function parseCombineInputFailure(message: string): ICombineInputFailure | null {
    const prefix = 'EVB_COMBINE_INPUT\n';
    if (!message.startsWith(prefix)) {
        return null;
    }
    let value: unknown;
    try {
        value = JSON.parse(message.slice(prefix.length));
    } catch {
        return null;
    }
    if (
        !isRecord(value) ||
        typeof value.input !== 'number' ||
        !Number.isSafeInteger(value.input) ||
        value.input < 0 ||
        typeof value.name !== 'string' ||
        !value.name ||
        typeof value.detail !== 'string'
    ) {
        return null;
    }
    const page = value.page;
    if (page !== null && page !== undefined && (typeof page !== 'number' || !Number.isSafeInteger(page) || page < 1)) {
        return null;
    }
    return { input: value.input, name: value.name, page: typeof page === 'number' ? page : null, detail: value.detail };
}
