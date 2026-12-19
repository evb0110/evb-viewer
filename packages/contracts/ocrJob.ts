import { assertNever } from '@contracts/assertNever';
import type { IOcrDiagnostic, IOcrSearchablePdfOptions, TOcrSearchablePdfPages } from '@contracts/electronApiOcr';
import type { OcrDiagnostic, OcrOptions, OcrPageSelection } from '@contracts/engine.generated';
import {
    findOcrLanguage,
    getEarlyPrintModelCodes,
    isLatinScriptOcrLanguage,
    OCR_MODEL_CODES,
    type TOcrLanguageCode,
    type TOcrModelCode,
    withOcrModelSublanguages,
} from '@contracts/ocrLanguages';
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

function getSelectionLanguageSets(selection: TOcrSearchablePdfPages): readonly (readonly string[])[] {
    if (Array.isArray(selection)) {
        return selection.map((page) => page.languages);
    }
    return selection.kind === 'pages' ? selection.pages.map((page) => page.languages) : [selection.languages];
}

export interface IOcrSelectionModels {
    readonly requestedLanguages: readonly TOcrLanguageCode[];
    readonly requiredModels: readonly TOcrModelCode[];
    readonly optionalModels: readonly TOcrModelCode[];
}

/**
 * Resolves the required models (including sublanguages like `ell` -> `grc`) and
 * eligible optional early-print models (`ita_old`, `fra`, and `lat_dictionary`
 * when Latin is selected) for a normalized OCR page selection.
 */
export function collectOcrSelectionModels(selection: TOcrSearchablePdfPages): IOcrSelectionModels {
    const languageSets = getSelectionLanguageSets(selection);
    const requestedLanguages: TOcrLanguageCode[] = [];
    const seenLanguages = new Set<string>();
    const optionalCandidates = new Set<TOcrModelCode>();

    for (const languages of languageSets) {
        for (const rawCode of languages) {
            const known = findOcrLanguage(rawCode)?.code;
            if (known !== undefined && !seenLanguages.has(known)) {
                seenLanguages.add(known);
                requestedLanguages.push(known);
            }
        }
        if (languages.length > 0 && languages.every(isLatinScriptOcrLanguage)) {
            for (const code of languages) {
                for (const model of getEarlyPrintModelCodes(code)) {
                    optionalCandidates.add(model);
                }
            }
        }
    }

    const requiredModels = withOcrModelSublanguages(requestedLanguages);
    const requiredSet = new Set<TOcrModelCode>(requiredModels);
    const optionalModels = [...optionalCandidates].filter((code) => !requiredSet.has(code));

    return {
        requestedLanguages,
        requiredModels,
        optionalModels,
    };
}

export function toOcrDiagnostics(diagnostics: readonly OcrDiagnostic[]): IOcrDiagnostic[] {
    return diagnostics.map((diagnostic) => ({
        code: diagnostic.code,
        severity: diagnostic.severity,
        message: diagnostic.message,
        ...(diagnostic.pageNumber === undefined ? {} : { pageNumber: requirePageNumber(diagnostic.pageNumber) }),
    }));
}
