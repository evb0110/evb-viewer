import { assertNever } from '@contracts/assertNever';
import type { IOcrDiagnostic, IOcrSearchablePdfOptions, TOcrSearchablePdfPages } from '@contracts/electronApiOcr';
import type { OcrDiagnostic, OcrOptions, OcrPageSelection } from '@contracts/engine.generated';
import { OCR_MODEL_CODES, type TOcrModelCode } from '@contracts/ocrLanguages';
import { requirePageNumber } from '@contracts/pageNumbers';

const SHA256_HEX_PATTERN = /^[a-f0-9]{64}$/u;
const OCR_MODEL_CODE_MAP: ReadonlyMap<string, TOcrModelCode> = new Map(OCR_MODEL_CODES.map((code) => [code, code]));

export function parseValidOcrSha256(value: unknown): string | undefined {
    return typeof value === 'string' && SHA256_HEX_PATTERN.test(value) ? value : undefined;
}

/** Narrow model codes returned by the engine to known pinned registry codes, preserving order without duplicates. */
export function filterValidOcrModelCodes(codes: readonly string[]): TOcrModelCode[] {
    const seen = new Set<TOcrModelCode>();
    const result: TOcrModelCode[] = [];
    for (const code of codes) {
        const known = OCR_MODEL_CODE_MAP.get(code);
        if (known !== undefined && !seen.has(known)) {
            seen.add(known);
            result.push(known);
        }
    }
    return result;
}

export function getOcrPageSelectionCount(selection: TOcrSearchablePdfPages): number {
    if (Array.isArray(selection)) {
        return selection.length;
    }
    switch (selection.kind) {
        case 'all':
            return selection.pageCount;
        case 'range':
            return selection.lastPage - selection.firstPage + 1;
        case 'ranges':
            return selection.ranges.reduce((count, pageRange) => count + pageRange.lastPage - pageRange.firstPage + 1, 0);
        case 'pages':
            return selection.pages.length;
        default:
            return assertNever(selection);
    }
}

export function getFirstOcrSelectionPage(selection: TOcrSearchablePdfPages): number {
    if (Array.isArray(selection)) {
        return selection[0]?.pageNumber ?? 0;
    }
    switch (selection.kind) {
        case 'all':
            return 1;
        case 'range':
            return selection.firstPage;
        case 'ranges':
            return selection.ranges[0]?.firstPage ?? 0;
        case 'pages':
            return selection.pages[0]?.pageNumber ?? 0;
        default:
            return assertNever(selection);
    }
}

export function toEngineOcrPageSelection(selection: TOcrSearchablePdfPages): OcrPageSelection {
    if (Array.isArray(selection)) {
        return {
            kind: 'pages',
            pages: selection.map(({ pageNumber, languages }) => ({
                pageNumber,
                languages: [...languages],
            })),
        };
    }
    switch (selection.kind) {
        case 'all':
            return {
                kind: 'all',
                pageCount: selection.pageCount,
                languages: [...selection.languages],
            };
        case 'range':
            return {
                kind: 'range',
                firstPage: selection.firstPage,
                lastPage: selection.lastPage,
                languages: [...selection.languages],
            };
        case 'ranges':
            return {
                kind: 'ranges',
                ranges: selection.ranges.map(({ firstPage, lastPage }) => ({ firstPage, lastPage })),
                languages: [...selection.languages],
            };
        case 'pages':
            return {
                kind: 'pages',
                pages: selection.pages.map(({ pageNumber, languages }) => ({
                    pageNumber,
                    languages: [...languages],
                })),
            };
        default:
            return assertNever(selection);
    }
}

export function buildEngineOcrOptions(
    selection: TOcrSearchablePdfPages,
    options: IOcrSearchablePdfOptions,
    models: readonly string[],
    extra: { selectOnly?: boolean } = {},
): OcrOptions {
    return {
        pages: toEngineOcrPageSelection(selection),
        models: [...models],
        ...(extra.selectOnly ? { selectOnly: true } : {}),
        ...(options.renderDpi === undefined ? {} : { renderDpi: options.renderDpi }),
        ...(options.qualityProfile === undefined ? {} : { qualityProfile: options.qualityProfile }),
        ...(options.preprocessingMode === undefined ? {} : { preprocessingMode: options.preprocessingMode }),
        ...(options.pageSegmentationMode === undefined ? {} : { pageSegmentationMode: options.pageSegmentationMode }),
        ...(options.supersessionPolicy === undefined ? {} : { supersessionPolicy: options.supersessionPolicy }),
        ...(options.replaceAllAcknowledged === undefined ? {} : { replaceAllAcknowledged: options.replaceAllAcknowledged }),
    };
}

export function toOcrDiagnostics(diagnostics: readonly OcrDiagnostic[]): IOcrDiagnostic[] {
    return diagnostics.flatMap(({ code, severity, message, pageNumber }) =>
        // Only the desktop app names the pages it was not sure of.
        code === 'OCR_LOW_CONFIDENCE'
            ? []
            : [{ code, severity, message, ...(pageNumber === undefined ? {} : { pageNumber: requirePageNumber(pageNumber) }) }],
    );
}
