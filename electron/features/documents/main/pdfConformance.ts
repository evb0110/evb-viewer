import { isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import { stat } from 'fs/promises';
import type { IPdfConformanceProfile, IPdfValidationResult } from '@contracts/pdfConformance';
import {
    extractQpdfWarnings,
    parseQpdfPageCount,
    QPDF_SUCCESS_EXIT_CODES,
    resolveQpdfValidationTimeoutMs,
    QPDF_VALIDATE_MAX_TIMEOUT_MS,
    QPDF_STRUCTURAL_VALIDATE_TIMEOUT_MS,
} from '@pdf-core/qpdfCommands';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { encodeSerializableErrorEnvelope } from '@contracts/serializableError';
import { runDesktopQpdfWasm } from '@electron/native-tools/qpdfWasmWorkerClient';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { mainJobBroker } from '@electron/resources/jobBroker';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import {
    analyzePdfConformancePath,
    validatePdfStructureFromPath,
    type IPdfConformancePathAnalysisOptions,
} from '@electron/features/documents/main/pdfConformancePathAnalysis';

const logger = createLogger('documents-pdfConformance');
const QPDF_VALIDATE_COMMAND_LABEL = 'qpdf(validate-pdf)';
const QPDF_VALIDATE_TIMEOUT_PATTERN = /^qpdf\(validate-pdf\) timed out after \d+ms$/u;
const QPDF_OPENING_VALIDATE_COMMAND_LABEL = 'qpdf(validate-pdf-opening)';
const QPDF_SAVE_VALIDATE_COMMAND_LABEL = 'qpdf(validate-pdf-structure)';

export type { IPdfConformancePathAnalysisOptions };

type TPdfFileStat = Awaited<ReturnType<typeof stat>>;

async function tryStatPdfFile(filePath: string): Promise<TPdfFileStat | null> {
    try {
        return await stat(filePath);
    } catch {
        return null;
    }
}

export async function analyzePdfConformanceFile(
    filePath: string,
    options: IPdfConformancePathAnalysisOptions = {},
): Promise<IPdfConformanceProfile> {
    const timeoutMs = options.timeoutMs ?? QPDF_VALIDATE_MAX_TIMEOUT_MS;
    const timeoutController = new AbortController();
    const timeoutTimer = setTimeout(() => {
        timeoutController.abort(new Error(`PDF conformance analysis timed out after ${timeoutMs}ms`));
    }, timeoutMs);
    timeoutTimer.unref?.();
    const operationSignal = options.signal ? AbortSignal.any([options.signal, timeoutController.signal]) : timeoutController.signal;
    try {
        const result = await mainJobBroker.run(
            {
                ownerId: 'pdf-conformance',
                kind: 'pdf-conformance',
                priority: 'background',
                memoryAdmissionTimeoutMs: null,
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 512 * 1024 * 1024,
                    nativeProcesses: 1,
                    ioWeight: 1,
                },
                signal: operationSignal,
            },
            (brokerRun) =>
                analyzePdfConformancePath(filePath, {
                    ...options,
                    timeoutMs,
                    signal: operationSignal,
                    brokerRun,
                }),
        );
        logger.debug('PDF conformance analysis completed', { filePath });
        return result;
    } catch (error) {
        if (isAbortError(error) || options.signal?.aborted) {
            logger.info('PDF conformance analysis canceled', { filePath });
        } else {
            logger.warn('PDF conformance analysis failed', { filePath, error: getErrorMessage(error) });
        }
        throw error;
    } finally {
        clearTimeout(timeoutTimer);
    }
}

function throwIfValidationMustRefuse(error: unknown, signal?: AbortSignal) {
    if (
        isWasmIntegrityError(error) ||
        error instanceof DocumentOpenRefusalError ||
        getUnprovenNativeTerminationDetail(error) !== undefined ||
        isAbortError(error)
    ) {
        throw error;
    }
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

async function validatePdfFileWithStructuralFallback(
    filePath: string,
    primaryError: unknown,
    reasonLabel: string,
    options: IPdfConformancePathAnalysisOptions = {},
): Promise<IPdfValidationResult> {
    try {
        await validatePdfStructureFromPath(filePath, {
            ...options,
            timeoutMs: QPDF_VALIDATE_MAX_TIMEOUT_MS,
        });
        logger.warn('Fallback PDF structure validation succeeded', {
            qpdfValidationReason: reasonLabel,
            filePath,
            error: getErrorMessage(primaryError),
        });
        return {
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: [`qpdf validation ${reasonLabel}; fallback PDF structure validation succeeded.`],
        };
    } catch (fallbackError) {
        throwIfValidationMustRefuse(fallbackError, options.signal);
        return {
            isValid: false,
            tool: 'qpdf',
            errors: [`${getErrorMessage(primaryError)}; fallback PDF structure validation failed: ${getErrorMessage(fallbackError)}`],
            warnings: [],
        };
    }
}

export async function validatePdfFile(filePath: string, options: IPdfConformancePathAnalysisOptions = {}): Promise<IPdfValidationResult> {
    const fileStat = await tryStatPdfFile(filePath);
    const validationTimeoutMs = resolveQpdfValidationTimeoutMs(fileStat?.size);
    try {
        const result = await runDesktopQpdfWasm(
            { command: 'check', inputPath: filePath },
            {
                timeoutMs: validationTimeoutMs,
                allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
                commandLabel: QPDF_VALIDATE_COMMAND_LABEL,
                ...(options.signal ? { signal: options.signal } : {}),
                ...(options.cancelGroup ? { cancelGroup: options.cancelGroup } : {}),
            },
        );

        return {
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: [...extractQpdfWarnings(result.stdout), ...extractQpdfWarnings(result.stderr)],
        };
    } catch (error) {
        throwIfValidationMustRefuse(error, options.signal);
        if (hasNativeErrorCode(error) && error.code === 'too-large') {
            return validatePdfFileWithStructuralFallback(filePath, error, 'exceeded qpdf WebAssembly limits', {
                ...options,
                strict: true,
            });
        }
        if (error instanceof Error && QPDF_VALIDATE_TIMEOUT_PATTERN.test(getErrorMessage(error))) {
            return validatePdfFileWithStructuralFallback(filePath, error, `timed out after ${validationTimeoutMs}ms`, options);
        }
        return {
            isValid: false,
            tool: 'qpdf',
            errors: [error instanceof Error ? getErrorMessage(error) : 'PDF validation failed'],
            warnings: [],
        };
    }
}

async function validatePdfFileWithPageCount(
    filePath: string,
    commandLabel: string,
    options: IPdfConformancePathAnalysisOptions = {},
): Promise<IPdfValidationResult> {
    try {
        const result = await runDesktopQpdfWasm(
            { command: 'page-count', inputPath: filePath },
            {
                timeoutMs: QPDF_STRUCTURAL_VALIDATE_TIMEOUT_MS,
                allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
                commandLabel,
                ...(options.signal ? { signal: options.signal } : {}),
                ...(options.cancelGroup ? { cancelGroup: options.cancelGroup } : {}),
            },
        );
        const pageCount = parseQpdfPageCount(result.stdout);
        if (pageCount === 0) {
            if (commandLabel === QPDF_OPENING_VALIDATE_COMMAND_LABEL) {
                throw new DocumentOpenRefusalError(
                    'no-pages',
                    encodeSerializableErrorEnvelope({
                        code: 'no-pages',
                        message: 'This PDF has no pages',
                    }),
                );
            }
            return {
                isValid: false,
                tool: 'qpdf',
                errors: ['PDF has no pages'],
                warnings: [],
            };
        }
        if (pageCount === null) {
            return {
                isValid: false,
                tool: 'qpdf',
                errors: ['PDF structural validation returned an invalid page count'],
                warnings: [],
            };
        }
        return {
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: extractQpdfWarnings(result.stderr),
        };
    } catch (error) {
        throwIfValidationMustRefuse(error, options.signal);
        if (hasNativeErrorCode(error) && error.code === 'too-large') {
            return validatePdfFileWithStructuralFallback(filePath, error, 'exceeded qpdf WebAssembly limits', {
                ...options,
                strict: true,
            });
        }
        return {
            isValid: false,
            tool: 'qpdf',
            errors: [error instanceof Error ? getErrorMessage(error) : 'PDF structural validation failed'],
            warnings: [],
        };
    }
}

// Opening authorization is layered. qpdf proves that the page tree is readable,
// then the viewer checks the viewport and first render before the document is
// presented. This same structural check is the save boundary after the mutation
// owner has already performed the expensive full validation.
export function validatePdfFileForOpening(filePath: string, options: IPdfConformancePathAnalysisOptions = {}) {
    return validatePdfFileWithPageCount(filePath, QPDF_OPENING_VALIDATE_COMMAND_LABEL, options);
}

export function validatePdfFileForSave(filePath: string, options: IPdfConformancePathAnalysisOptions = {}) {
    return validatePdfFileWithPageCount(filePath, QPDF_SAVE_VALIDATE_COMMAND_LABEL, options);
}
