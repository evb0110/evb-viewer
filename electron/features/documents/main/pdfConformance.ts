import type { IPdfValidationResult } from '@contracts/pdfConformance';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { encodeSerializableErrorEnvelope } from '@contracts/serializableError';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { runDesktopEngine } from '@electron/engine';
import { isAbortError } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';
import type { IPdfConformancePathAnalysisOptions } from '@electron/features/documents/main/pdfConformancePathAnalysis';
export {
    analyzePdfConformancePath as analyzePdfConformanceFile,
    type IPdfConformancePathAnalysisOptions,
} from '@electron/features/documents/main/pdfConformancePathAnalysis';

async function validate(
    filePath: string,
    purpose: 'check' | 'open' | 'save',
    { signal }: IPdfConformancePathAnalysisOptions = {},
    objects?: string[],
): Promise<IPdfValidationResult> {
    try {
        const { report } = await runDesktopEngine(
            {
                kind: 'pdf-structure',
                options: objects?.length ? { kind: 'inspect', objects } : { kind: purpose === 'check' ? 'check' : 'page-count' },
            },
            [filePath],
            { signal },
        );
        if (report.pageCount === 0) {
            throw Object.assign(new Error('This PDF has no pages'), { code: 'no-pages' });
        }
        return { isValid: true, tool: 'native', errors: [], warnings: report.warnings };
    } catch (error) {
        signal?.throwIfAborted();
        if (isAbortError(error)) {
            throw error;
        }
        if (purpose === 'open' && hasNativeErrorCode(error) && error.code === 'no-pages') {
            throw new DocumentOpenRefusalError(
                'no-pages',
                encodeSerializableErrorEnvelope({
                    code: 'no-pages',
                    message: 'This PDF has no pages',
                }),
            );
        }
        return { isValid: false, tool: 'native', errors: [getErrorMessage(error)], warnings: [] };
    }
}

export function validatePdfFile(filePath: string, options?: IPdfConformancePathAnalysisOptions, objects?: string[]) {
    return validate(filePath, 'check', options, objects);
}

export function validatePdfFileForOpening(filePath: string, options?: IPdfConformancePathAnalysisOptions) {
    return validate(filePath, 'open', options);
}

export function validatePdfFileForSave(filePath: string, options?: IPdfConformancePathAnalysisOptions) {
    return validate(filePath, 'save', options);
}
