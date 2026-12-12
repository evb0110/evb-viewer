import { getErrorMessage } from '@electron/utils/error';
import { requireRequestId, type TRequestId } from '@contracts/shared';
import { createEpochMs } from '@contracts/timestamps';
import type { IOcrErrorEnvelope, IOcrSearchablePdfOptions, TOcrSearchablePdfPages, TOcrErrorCode } from '@contracts/electronApiOcr';
import { normalizeOcrPageSelection, normalizeOcrSearchablePdfOptions, OcrPayloadValidationError } from '@contracts/ocrRequestValidation';

interface IOcrCreateSearchablePdfPayload {
    sourcePdfPath: string;
    pages: TOcrSearchablePdfPages;
    requestId: TRequestId;
    options: IOcrSearchablePdfOptions;
}

const MAX_REQUEST_ID_LENGTH = 128;
const MAX_ERROR_DETAILS_LENGTH = 512;

function trimErrorDetails(input: string) {
    const normalized = input.trim();
    if (normalized.length <= MAX_ERROR_DETAILS_LENGTH) {
        return normalized;
    }
    return `${normalized.slice(0, MAX_ERROR_DETAILS_LENGTH - 3)}...`;
}

function asString(value: unknown, fieldName: string, maxLength = 1_024) {
    if (typeof value !== 'string') {
        throw new OcrPayloadValidationError(`${fieldName} must be a string`);
    }
    const trimmed = value.trim();
    if (!trimmed) {
        throw new OcrPayloadValidationError(`${fieldName} must not be empty`);
    }
    if (trimmed.length > maxLength) {
        throw new OcrPayloadValidationError(`${fieldName} exceeds maximum length (${maxLength})`);
    }
    return trimmed;
}

function asRequestId(value: unknown, fieldName: string) {
    const normalized = asString(value, fieldName, MAX_REQUEST_ID_LENGTH);
    return requireRequestId(normalized);
}

export function validateCreateSearchablePdfPayload(
    sourcePdfPathPayload: unknown,
    pagesPayload: unknown,
    requestIdPayload: unknown,
    renderDpiOrOptionsPayload?: unknown,
): IOcrCreateSearchablePdfPayload {
    return {
        pages: normalizeOcrPageSelection(pagesPayload),
        sourcePdfPath: asString(sourcePdfPathPayload, 'sourcePdfPath', 4_096),
        requestId: asRequestId(requestIdPayload, 'requestId'),
        options: normalizeOcrSearchablePdfOptions(renderDpiOrOptionsPayload),
    };
}

export function validateCancelRequestId(requestIdPayload: unknown) {
    return asRequestId(requestIdPayload, 'requestId');
}

export function buildOcrErrorEnvelope(
    code: TOcrErrorCode,
    message: string,
    options: {
        retryable?: boolean;
        details?: string;
    } = {},
): IOcrErrorEnvelope {
    return {
        code,
        message,
        retryable: options.retryable ?? false,
        details: {
            timestamp: createEpochMs(),
            ...(options.details ? { details: trimErrorDetails(options.details) } : {}),
        },
    };
}

export function toOcrErrorEnvelope(
    error: unknown,
    fallbackCode: TOcrErrorCode = 'OCR_INTERNAL_ERROR',
    retryable = false,
): IOcrErrorEnvelope {
    if (error instanceof OcrPayloadValidationError) {
        return buildOcrErrorEnvelope(error.code, error.message, { retryable: false });
    }
    if (error instanceof Error) {
        return buildOcrErrorEnvelope(fallbackCode, getErrorMessage(error) || 'Unknown OCR error', { retryable });
    }
    return buildOcrErrorEnvelope(fallbackCode, 'Unknown OCR error', { retryable });
}
