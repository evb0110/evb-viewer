export const PDF_ENGINE_ERROR_CODES = [
    'encrypted',
    'needs-password',
    'too-large',
    'corrupt-xref',
    'unsupported-filter',
    'no-pages',
    'invalid-request',
    'io',
    'timeout',
    'panic',
    'native-failure',
] as const satisfies readonly string[];

export type TPdfEngineErrorCode = (typeof PDF_ENGINE_ERROR_CODES)[number];

export interface IPdfEngineErrorEnvelope {
    readonly code: TPdfEngineErrorCode;
    readonly message: string;
    readonly details?: unknown;
    readonly retryable?: boolean | undefined;
}

export interface IPdfEngineErrorOptions {
    readonly cause?: unknown;
    readonly details?: unknown;
    readonly retryable?: boolean | undefined;
}

/**
 * Typed error raised by `@evb/pdf-engine` when a PDF cannot be parsed,
 * queried, or rendered, preserving the native engine's kebab-case error code.
 */
export class PdfEngineError extends Error {
    readonly code: TPdfEngineErrorCode;
    readonly details: unknown;
    readonly retryable: boolean | undefined;

    constructor(code: TPdfEngineErrorCode, message: string, options?: IPdfEngineErrorOptions) {
        super(message, options?.cause === undefined ? undefined : { cause: options.cause });
        this.name = 'PdfEngineError';
        this.code = code;
        this.details = options?.details;
        this.retryable = options?.retryable;
    }
}

/**
 * Raised when text extraction encounters a PDF page whose text cannot be
 * extracted completely (for example unsupported encodings or unmapped ActualText).
 */
export class UnsupportedPdfPageTextError extends Error {
    readonly pageNumber: number;

    constructor(pageNumber: number) {
        super(`Unable to extract complete text from PDF page ${pageNumber}`);
        this.name = 'UnsupportedPdfPageTextError';
        this.pageNumber = pageNumber;
    }
}

/**
 * Raised when opening a range-backed PDF without WebAssembly JSPI support
 * (`WebAssembly.Suspending` and `WebAssembly.promising`) and without opting
 * into bounded materialization fallback.
 */
export class PdfRangeJspiUnavailableError extends Error {
    constructor(message = 'Range-backed PDF loading requires WebAssembly JSPI (WebAssembly.Suspending and WebAssembly.promising)') {
        super(message);
        this.name = 'PdfRangeJspiUnavailableError';
    }
}

/** Exhaustiveness guard for discriminated-union `switch` statements. */
export function assertNever(value: never, message = `Unexpected value: ${String(value)}`): never {
    throw new Error(message);
}

/** Extracts a non-empty message string from an arbitrary thrown value. */
export function getErrorMessage(error: unknown): string {
    if (error instanceof Error) {
        return error.message || error.name;
    }
    if (typeof error === 'string') {
        return error;
    }
    if (typeof error === 'object' && error !== null && 'message' in error) {
        const message = Reflect.get(error, 'message');
        if (typeof message === 'string' && message.length > 0) {
            return message;
        }
    }
    return String(error);
}

/** Creates an AbortError preserving an existing Error reason when supplied. */
export function createAbortError(reason?: unknown): Error {
    if (reason instanceof Error) {
        return reason;
    }
    const message = typeof reason === 'string' && reason.length > 0 ? reason : 'The operation was canceled';
    if (typeof DOMException === 'function') {
        return new DOMException(message, 'AbortError');
    }
    const error = new Error(message);
    error.name = 'AbortError';
    return error;
}

/** Whether `error` represents an abort or render cancellation. */
export function isAbortError(error: unknown): boolean {
    return (
        (typeof DOMException === 'function' && error instanceof DOMException && error.name === 'AbortError') ||
        (error instanceof Error && (error.name === 'AbortError' || error.name === 'RenderingCancelledException'))
    );
}

/**
 * Races `promise` against `signal` so callers stop waiting immediately upon
 * abort without leaking event listeners.
 */
export function awaitWithAbort<T>(promise: Promise<T>, signal: AbortSignal | undefined): Promise<T> {
    if (signal === undefined) {
        return promise;
    }
    if (signal.aborted) {
        promise.catch(() => undefined);
        return Promise.reject(createAbortError(signal.reason));
    }
    return new Promise<T>((resolve, reject) => {
        const onAbort = () => reject(createAbortError(signal.reason));
        signal.addEventListener('abort', onAbort, { once: true });
        promise.then(
            (value) => {
                signal.removeEventListener('abort', onAbort);
                resolve(value);
            },
            (error) => {
                signal.removeEventListener('abort', onAbort);
                reject(error);
            },
        );
    });
}

/** Converts a native error envelope into a typed `PdfEngineError`. */
export function createPdfEngineErrorFromEnvelope(envelope: IPdfEngineErrorEnvelope, cause?: unknown): PdfEngineError {
    return new PdfEngineError(envelope.code, envelope.message, {
        ...(cause === undefined ? {} : { cause }),
        ...(envelope.details === undefined ? {} : { details: envelope.details }),
        ...(envelope.retryable === undefined ? {} : { retryable: envelope.retryable }),
    });
}
