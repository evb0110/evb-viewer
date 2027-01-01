import type { IResolvedSearchMatchOptions } from '@contracts/search';
import { SEARCH_QUERY_MAX_LENGTH, SEARCH_REGEX_QUERY_MAX_LENGTH } from '@contracts/search';
import { SearchRegexError } from '@pdf-core/pdfSearchCore';
export type { IDocumentSearchMatch } from '@app/modules/document-viewer/search/documentSearch';

export const DEFAULT_DOCUMENT_SEARCH_OPTIONS: IResolvedSearchMatchOptions = Object.freeze({
    matchCase: false,
    wholeWord: false,
    useRegex: false,
});

/** UI quotes preserve intentional outer spaces; providers receive the literal query. */
export function resolveDocumentSearchQuery(query: string) {
    const trimmed = query.trim();
    return trimmed.length >= 2 && trimmed.startsWith('"') && trimmed.endsWith('"') ? trimmed.slice(1, -1) : trimmed;
}

export function getDocumentSearchQueryError(query: string, options: IResolvedSearchMatchOptions) {
    const count = options.useRegex ? SEARCH_REGEX_QUERY_MAX_LENGTH : SEARCH_QUERY_MAX_LENGTH;
    return query.length > count ? { key: 'searchResults.queryTooLong' as const, count } : null;
}

/** The engine reads the pattern; one it refuses is the reader's to correct, not a failed search. */
export function getDocumentSearchRegexErrorKey(error: unknown) {
    if (!(error instanceof SearchRegexError)) {
        return null;
    }
    return error.code === 'SEARCH_REGEX_INVALID' ? ('searchResults.invalidRegex' as const) : ('searchResults.regexTooComplex' as const);
}
