import type { TNativeErrorCode } from '@contracts/nativeErrors';

export class PdfSearchNativeError extends Error {
    readonly code: TNativeErrorCode;

    constructor(code: TNativeErrorCode, message: string, options?: ErrorOptions) {
        super(message, options);
        this.name = 'PdfSearchNativeError';
        this.code = code;
    }
}
