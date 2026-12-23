import { uniq } from 'es-toolkit/array';
import type { IOcrDiagnostic, TOcrDiagnosticCode } from '@contracts/electronApiOcr';
import type { TTranslateFn, TTranslationKey } from '@i18n-app';

const ocrDiagnosticMessageKeys = {
    OCR_PREPROCESSING_UNAVAILABLE: 'ocr.diagnostic.preprocessingUnavailable',
    OCR_PREPROCESSING_FAILED: 'ocr.diagnostic.preprocessingFailed',
    OCR_PREPROCESSING_GEOMETRY_CHANGED: 'ocr.diagnostic.preprocessingGeometryChanged',
    OCR_SOURCE_DPI_LIMITED: 'ocr.diagnostic.sourceDpiLimited',
    OCR_RASTER_DPI_LIMITED: 'ocr.diagnostic.rasterDpiLimited',
    OCR_EXISTING_TEXT_SKIPPED: 'ocr.diagnostic.existingTextSkipped',
    OCR_EARLY_PRINT_UNAVAILABLE: 'ocr.diagnostic.earlyPrintUnavailable',
    OCR_NO_TEXT_RECOGNIZED: 'ocr.diagnostic.noTextRecognized',
} as const satisfies Record<TOcrDiagnosticCode, TTranslationKey>;

export function localizeOcrDiagnostic(diagnostic: IOcrDiagnostic, t: TTranslateFn) {
    return t(ocrDiagnosticMessageKeys[diagnostic.code], { page: diagnostic.pageNumber ?? 0 });
}

export function countKeptExistingTextPages(diagnostics: readonly IOcrDiagnostic[] | undefined) {
    return (
        diagnostics?.filter((diagnostic) => diagnostic.code === 'OCR_EXISTING_TEXT_SKIPPED' && diagnostic.severity === 'info').length ?? 0
    );
}

/**
 * Formats the toast description when every requested page was skipped.
 * Keeps the single-page notice for one named page and collapses multi-page
 * skips into one count (including diagnostics omitted past the job cap).
 */
export function formatOcrNoPagesToProcessDescription(
    diagnostics: readonly IOcrDiagnostic[] | undefined,
    omittedCount: number | undefined,
    t: TTranslateFn,
) {
    const infoDiagnostics = diagnostics?.filter((diagnostic) => diagnostic.severity === 'info') ?? [];
    const keptDiagnostics = infoDiagnostics.filter((diagnostic) => diagnostic.code === 'OCR_EXISTING_TEXT_SKIPPED');
    const keptCount = keptDiagnostics.length > 0 ? keptDiagnostics.length + (omittedCount ?? 0) : 0;
    const singleKeptPage = keptCount === 1 ? keptDiagnostics[0] : undefined;
    const keptSummary =
        singleKeptPage?.pageNumber !== undefined
            ? localizeOcrDiagnostic(singleKeptPage, t)
            : keptCount > 0
              ? t('ocr.existingTextKept', { count: keptCount })
              : null;
    const otherInfos = infoDiagnostics
        .filter((diagnostic) => diagnostic.code !== 'OCR_EXISTING_TEXT_SKIPPED')
        .map((diagnostic) => localizeOcrDiagnostic(diagnostic, t));
    return uniq([keptSummary, ...otherInfos].filter((message) => message !== null && message.length > 0)).join('\n');
}
