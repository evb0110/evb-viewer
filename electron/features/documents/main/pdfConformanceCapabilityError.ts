const _PDF_CONFORMANCE_CAPABILITY_ERROR_CODES = ['native-unavailable', 'native-failure', 'structural-output-too-large'] as const;

export type TPdfConformanceCapabilityErrorCode = (typeof _PDF_CONFORMANCE_CAPABILITY_ERROR_CODES)[number];

export interface IPdfConformanceCapabilityErrorOptions {
    cause?: unknown;
    operation?: string;
}

/**
 * Path-backed conformance could not be established without materializing the
 * document. Callers must keep the path flow fail-closed instead of retrying
 * with a whole-document byte read.
 */
export class PdfConformanceCapabilityError extends Error {
    public readonly code: TPdfConformanceCapabilityErrorCode;
    public readonly operation: string | undefined;

    public constructor(code: TPdfConformanceCapabilityErrorCode, message: string, options: IPdfConformanceCapabilityErrorOptions = {}) {
        super(message, options);
        this.name = 'PdfConformanceCapabilityError';
        this.code = code;
        this.operation = options.operation;
    }
}
