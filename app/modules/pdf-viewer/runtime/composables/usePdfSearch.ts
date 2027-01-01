import { normalizePdfViewRotation } from '@app/utils/pdfViewRotation';
import { getErrorMessage } from '@app/utils/error';
import { pageNumberToPageIndex, type TPageIndex } from '@contracts/pageNumbers';

import type { IPdfPageMatches, IPdfSearchMatch, TSearchDirection } from '@app/types/pdfUi';
import { mapPdfSearchResultToUiMatch, mapPdfSearchResultToUiPageMatchEntry } from '@app/types/pdfUi';
import type {
    IPdfSearchRequestOptions,
    IPdfSearchResponse,
    IPdfSearchResult,
    IResolvedSearchMatchOptions,
    ISearchMatchOptions,
    TSearchResultOffset,
} from '@contracts/search';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { createRequestId, type TRequestId } from '@contracts/shared';
import type { MaybeRefOrGetter } from 'vue';
import { findSearchErrorEnvelope, PDF_SEARCH_MIN_QUERY_LENGTH, SEARCH_RESULT_LIMIT } from '@contracts/search';
import { tryOnScopeDispose } from '@vueuse/core';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getSearchCapability } from '@app/utils/getSearchCapability';
import {
    getDocumentSearchQueryError,
    getDocumentSearchRegexErrorKey,
    resolveDocumentSearchQuery,
    type IDocumentSearchProgress,
} from '@app/modules/document-viewer/public/search';

interface IUsePdfSearchOptions {
    documentRevisionToken?: MaybeRefOrGetter<TDocumentRevisionToken | null | undefined>;
}

/** The admitted run: a new query, or a result-window continuation with its direction. */
interface IScheduledPdfSearch {
    resultOffset?: TSearchResultOffset;
    direction?: TSearchDirection | undefined;
    targetMatchIndex?: number | undefined;
    runId: number;
    query: string;
    pdfPath: string;
    documentRevisionToken: TDocumentRevisionToken | null;
    pageCount?: number;
    options: IResolvedSearchMatchOptions;
    /** Set when this run published its response. */
    completed?: boolean;
}

function normalizeDocumentRevisionToken(token: TDocumentRevisionToken | null | undefined) {
    return typeof token === 'string' && token.length > 0 ? token : null;
}

function mixSearchSignatureHash(hash: number, value: number) {
    return Math.imul(hash ^ (value >>> 0), 16777619);
}

function mixSearchWordGeometry(hash: number, words: IPdfSearchMatch['words']) {
    let nextHash = mixSearchSignatureHash(hash, words?.length ?? 0);
    words?.forEach((word) => {
        nextHash = mixSearchSignatureHash(nextHash, Math.round(word.x * 100));
        nextHash = mixSearchSignatureHash(nextHash, Math.round(word.y * 100));
        nextHash = mixSearchSignatureHash(nextHash, Math.round(word.width * 100));
        nextHash = mixSearchSignatureHash(nextHash, Math.round(word.height * 100));
    });
    return nextHash;
}

function areSearchWordsEqual(left: IPdfSearchMatch['words'], right: IPdfSearchMatch['words']) {
    if (left === right) {
        return true;
    }
    if (!left || !right || left.length !== right.length) {
        return false;
    }
    for (let index = 0; index < left.length; index += 1) {
        const a = left[index]!;
        const b = right[index]!;
        if (a.text !== b.text || a.x !== b.x || a.y !== b.y || a.width !== b.width || a.height !== b.height) {
            return false;
        }
    }
    return true;
}

function areSearchExcerptsEqual(left: IPdfSearchResult['excerpt'] | undefined, right: IPdfSearchResult['excerpt'] | undefined) {
    if (left === right) {
        return true;
    }
    if (!left || !right) {
        return false;
    }
    return (
        left.prefix === right.prefix &&
        left.suffix === right.suffix &&
        left.before === right.before &&
        left.match === right.match &&
        left.after === right.after
    );
}

function areSearchResultsEqual(left: IPdfSearchResult, right: IPdfSearchResult) {
    if (left === right) {
        return true;
    }
    return (
        left.pageNumber === right.pageNumber &&
        left.pageMatchIndex === right.pageMatchIndex &&
        left.matchIndex === right.matchIndex &&
        left.startOffset === right.startOffset &&
        left.endOffset === right.endOffset &&
        left.rotation === right.rotation &&
        left.pageWidth === right.pageWidth &&
        left.pageHeight === right.pageHeight &&
        areSearchExcerptsEqual(left.excerpt, right.excerpt) &&
        areSearchWordsEqual(left.words, right.words)
    );
}

function areSearchResultListsEqual(left: readonly IPdfSearchResult[], right: readonly IPdfSearchResult[]) {
    if (left === right) {
        return true;
    }
    if (left.length !== right.length) {
        return false;
    }
    for (let index = 0; index < left.length; index += 1) {
        if (!areSearchResultsEqual(left[index]!, right[index]!)) {
            return false;
        }
    }
    return true;
}

function areSearchOptionsEqual(left: ISearchMatchOptions | undefined, right: IResolvedSearchMatchOptions) {
    return (
        left !== undefined &&
        Boolean(left.matchCase) === right.matchCase &&
        Boolean(left.wholeWord) === right.wholeWord &&
        Boolean(left.useRegex) === right.useRegex
    );
}

function matchesExistingPageMatches(
    existing: IPdfPageMatches,
    pageSearchResults: readonly IPdfSearchResult[],
    query: string,
    options: IResolvedSearchMatchOptions,
) {
    if (
        existing.searchQuery !== query ||
        !areSearchOptionsEqual(existing.searchOptions, options) ||
        existing.matches.length !== pageSearchResults.length
    ) {
        return false;
    }
    for (let index = 0; index < pageSearchResults.length; index += 1) {
        const prev = existing.matches[index]!;
        const next = pageSearchResults[index]!;
        if (
            prev.matchIndex !== next.matchIndex ||
            prev.pageMatchIndex !== next.pageMatchIndex ||
            prev.start !== next.startOffset ||
            prev.end !== next.endOffset ||
            prev.rotation !== next.rotation ||
            prev.pageWidth !== next.pageWidth ||
            prev.pageHeight !== next.pageHeight ||
            !areSearchWordsEqual(prev.words, next.words)
        ) {
            return false;
        }
    }
    return true;
}

export const usePdfSearch = (hookOptions: IUsePdfSearchOptions = {}) => {
    const { t } = useTypedI18n();
    const searchQuery = ref('');
    const submittedSearchQuery = ref('');
    const submittedSearchOptions = shallowRef<IResolvedSearchMatchOptions>();
    const searchOptions = shallowRef<IResolvedSearchMatchOptions>({
        matchCase: false,
        wholeWord: false,
        useRegex: false,
    });
    const results = shallowRef<IPdfSearchMatch[]>([]);
    const pageMatches = shallowRef<Map<number, IPdfPageMatches>>(new Map());
    const currentResultIndex = ref(-1);
    const currentResultNavigationId = ref(0);
    const isSearching = ref(false);
    const searchError = ref<string | null>(null);
    const searchProgress = shallowRef<IDocumentSearchProgress | undefined>(undefined);
    const isTruncated = ref(false);
    let searchRunId = 0;
    let searchCommand: IScheduledPdfSearch | null = null;
    let progressCleanup: (() => void) | null = null;
    let activeRequestId: TRequestId | null = null;
    let resumeInterruptedSearch: (() => void) | null = null;

    const totalMatches = computed(() => results.value.length);
    const hasPartialResults = computed(() => isSearching.value && (results.value.length > 0 || isTruncated.value));
    const currentMatch = computed(() => (results.value.length > 0 ? currentResultIndex.value + 1 : 0));
    const currentResult = computed(() => {
        if (currentResultIndex.value >= 0 && currentResultIndex.value < results.value.length) {
            return results.value[currentResultIndex.value] ?? null;
        }
        return null;
    });

    function buildPageMatchSignatureToken(pageMatchData: IPdfPageMatches) {
        let hash = 2166136261;
        const mix = (value: number) => {
            hash = mixSearchSignatureHash(hash, value);
        };

        mix(pageMatchData.pageIndex);
        mix(pageMatchData.searchQuery.length);
        mix(pageMatchData.searchOptions?.matchCase ? 1 : 0);
        mix(pageMatchData.searchOptions?.wholeWord ? 1 : 0);
        mix(pageMatchData.searchOptions?.useRegex ? 1 : 0);
        mix(pageMatchData.matches.length);

        pageMatchData.matches.forEach((match) => {
            mix(match.matchIndex);
            mix(match.start);
            mix(match.end);
            mix(match.rotation ?? 0);
            mix(Math.round(match.pageWidth ?? 0));
            mix(Math.round(match.pageHeight ?? 0));
            hash = mixSearchWordGeometry(hash, match.words);
        });

        return `${pageMatchData.pageIndex}:${pageMatchData.matches.length}:${hash >>> 0}`;
    }

    function isSameSearchMatchTarget(first: IPdfSearchMatch | null, second: IPdfSearchMatch | null) {
        if (!first || !second) {
            return first === second;
        }

        return (
            first.pageIndex === second.pageIndex &&
            first.matchIndex === second.matchIndex &&
            first.startOffset === second.startOffset &&
            first.endOffset === second.endOffset &&
            (first.pageMatchIndex ?? null) === (second.pageMatchIndex ?? null)
        );
    }

    function cleanupProgressListener() {
        if (progressCleanup) {
            progressCleanup();
            progressCleanup = null;
        }
        if (!searchProgress.value?.coverage) {
            searchProgress.value = undefined;
        }
    }

    function normalizeSearchError(error: unknown) {
        const regexErrorKey = getDocumentSearchRegexErrorKey(error);
        if (regexErrorKey) {
            return t(regexErrorKey);
        }
        if (error instanceof Error && getErrorMessage(error) === 'ERR_BROWSER_SEARCH_TOO_LARGE') {
            return t('errors.search.browserTooLarge');
        }
        const envelope = findSearchErrorEnvelope(error);
        if (envelope) {
            BrowserLogger.debug('pdf-search', 'Search IPC failed with typed envelope', {
                code: envelope.code,
                retryable: envelope.retryable,
            });
            return envelope.message || t('errors.search.unavailable');
        }
        return t('errors.search.unavailable');
    }

    function getCurrentDocumentRevisionToken() {
        return normalizeDocumentRevisionToken(toValue(hookOptions.documentRevisionToken));
    }

    function isCurrentSearchRun(runId: number, documentRevisionToken: TDocumentRevisionToken | null) {
        return runId === searchRunId && getCurrentDocumentRevisionToken() === documentRevisionToken;
    }

    function createPageMatchEntry(
        pageIndex: TPageIndex,
        matches: IPdfPageMatches['matches'],
        query: string,
        options: IResolvedSearchMatchOptions,
    ): IPdfPageMatches {
        const pageMatchData: IPdfPageMatches = {
            pageIndex,
            pageText: '',
            searchQuery: query,
            searchOptions: { ...options },
            matches,
        };
        return {
            ...pageMatchData,
            signatureToken: buildPageMatchSignatureToken(pageMatchData),
        };
    }

    function normalizeSearchResponse(
        response: IPdfSearchResponse,
        query: string,
        options: IResolvedSearchMatchOptions,
        previousPageMatches?: ReadonlyMap<number, IPdfPageMatches>,
    ) {
        const mergedResults = response.results.map(mapPdfSearchResultToUiMatch);

        const pageResults = new Map<TPageIndex, IPdfSearchResult[]>();
        response.results.forEach((result) => {
            const pageIndex = pageNumberToPageIndex(result.pageNumber);
            const pageSearchResults = pageResults.get(pageIndex) ?? [];
            if (pageSearchResults.length === 0) {
                pageResults.set(pageIndex, pageSearchResults);
            }
            pageSearchResults.push(result);
        });

        const matchesMap = new Map<number, IPdfPageMatches>();
        for (const [pageIndex, pageSearchResults] of pageResults) {
            const existing = previousPageMatches?.get(pageIndex);
            if (existing && matchesExistingPageMatches(existing, pageSearchResults, query, options)) {
                matchesMap.set(pageIndex, existing);
                continue;
            }
            matchesMap.set(
                pageIndex,
                createPageMatchEntry(
                    pageIndex,
                    pageSearchResults.map((result) => mapPdfSearchResultToUiPageMatchEntry(result)),
                    query,
                    options,
                ),
            );
        }

        return {
            results: mergedResults,
            pageMatches: matchesMap,
        };
    }

    function commitSearchWindow(
        nextResults: IPdfSearchMatch[],
        nextPageMatches: Map<number, IPdfPageMatches>,
        truncated: boolean,
        coverage?: IPdfSearchResponse['coverage'],
        direction?: TSearchDirection,
        targetMatchIndex?: number,
    ) {
        const previousCurrentResult = currentResult.value;

        results.value = nextResults;
        pageMatches.value = nextPageMatches;
        isTruncated.value = truncated;
        if (coverage) {
            searchProgress.value = {
                processed: coverage.pagesScanned,
                total: coverage.pageCount,
                coverage,
            };
        }

        if (nextResults.length === 0) {
            currentResultIndex.value = -1;
            return;
        }

        if (direction || currentResultIndex.value < 0) {
            currentResultIndex.value =
                targetMatchIndex === undefined
                    ? direction === 'previous'
                        ? results.value.length - 1
                        : 0
                    : results.value.findIndex((match) => match.matchIndex === targetMatchIndex);
            currentResultNavigationId.value += 1;
            return;
        }

        const preservedCurrentResultIndex = nextResults.findIndex((match) => isSameSearchMatchTarget(match, previousCurrentResult));
        if (preservedCurrentResultIndex >= 0) {
            currentResultIndex.value = preservedCurrentResultIndex;
            const preserved = nextResults[preservedCurrentResultIndex]!;
            if (
                previousCurrentResult &&
                (Math.round(previousCurrentResult.pageWidth ?? 0) !== Math.round(preserved.pageWidth ?? 0) ||
                    Math.round(previousCurrentResult.pageHeight ?? 0) !== Math.round(preserved.pageHeight ?? 0) ||
                    previousCurrentResult.rotation !== preserved.rotation ||
                    mixSearchWordGeometry(2166136261, previousCurrentResult.words) !== mixSearchWordGeometry(2166136261, preserved.words))
            ) {
                currentResultNavigationId.value += 1;
            }
        } else if (currentResultIndex.value >= nextResults.length) {
            currentResultIndex.value = nextResults.length - 1;
            currentResultNavigationId.value += 1;
        } else if (!isSameSearchMatchTarget(previousCurrentResult, nextResults[currentResultIndex.value] ?? null)) {
            currentResultNavigationId.value += 1;
        }
    }

    function applySearchResponse(
        response: IPdfSearchResponse,
        query: string,
        options: IResolvedSearchMatchOptions,
        direction?: TSearchDirection,
        targetMatchIndex?: number,
    ) {
        const normalizedResponse = normalizeSearchResponse(response, query, options, pageMatches.value);
        commitSearchWindow(
            normalizedResponse.results,
            normalizedResponse.pageMatches,
            response.truncated,
            response.coverage,
            direction,
            targetMatchIndex,
        );
    }

    function applyStreamedProgressWindow(
        currentResults: IPdfSearchResult[],
        currentUiResults: IPdfSearchMatch[],
        incomingResults: readonly IPdfSearchResult[],
        resultsStartIndex: number | undefined,
        query: string,
        options: IResolvedSearchMatchOptions,
    ): {
        changed: boolean;
        results: IPdfSearchResult[];
        uiResults: IPdfSearchMatch[];
        pageMatches: Map<number, IPdfPageMatches>;
    } {
        if (resultsStartIndex !== undefined) {
            if (resultsStartIndex > currentResults.length) {
                return {
                    changed: false,
                    results: currentResults,
                    uiResults: currentUiResults,
                    pageMatches: pageMatches.value,
                };
            }
            if (resultsStartIndex === currentResults.length) {
                if (incomingResults.length === 0) {
                    return {
                        changed: false,
                        results: currentResults,
                        uiResults: currentUiResults,
                        pageMatches: pageMatches.value,
                    };
                }
                const nextResults = [...currentResults, ...incomingResults];
                const nextUiResults = [...currentUiResults, ...incomingResults.map(mapPdfSearchResultToUiMatch)];
                const addedByPage = new Map<TPageIndex, IPdfSearchResult[]>();
                for (const item of incomingResults) {
                    const pageIndex = pageNumberToPageIndex(item.pageNumber);
                    let list = addedByPage.get(pageIndex);
                    if (!list) {
                        list = [];
                        addedByPage.set(pageIndex, list);
                    }
                    list.push(item);
                }
                const nextPageMatches = new Map(pageMatches.value);
                for (const [pageIndex, addedForPage] of addedByPage) {
                    const existing = nextPageMatches.get(pageIndex);
                    const appendedMatches = addedForPage.map((result) => mapPdfSearchResultToUiPageMatchEntry(result));
                    if (existing && existing.searchQuery === query && areSearchOptionsEqual(existing.searchOptions, options)) {
                        nextPageMatches.set(
                            pageIndex,
                            createPageMatchEntry(pageIndex, [...existing.matches, ...appendedMatches], query, options),
                        );
                    } else {
                        nextPageMatches.set(pageIndex, createPageMatchEntry(pageIndex, appendedMatches, query, options));
                    }
                }
                return {
                    changed: true,
                    results: nextResults,
                    uiResults: nextUiResults,
                    pageMatches: nextPageMatches,
                };
            }
            if (resultsStartIndex === 0 && areSearchResultListsEqual(currentResults, incomingResults)) {
                return {
                    changed: false,
                    results: currentResults,
                    uiResults: currentUiResults,
                    pageMatches: pageMatches.value,
                };
            }
            const removedSlice = currentResults.slice(resultsStartIndex);
            if (areSearchResultListsEqual(removedSlice, incomingResults)) {
                return {
                    changed: false,
                    results: currentResults,
                    uiResults: currentUiResults,
                    pageMatches: pageMatches.value,
                };
            }
            const affectedPages = new Set<TPageIndex>();
            for (const item of removedSlice) {
                affectedPages.add(pageNumberToPageIndex(item.pageNumber));
            }
            for (const item of incomingResults) {
                affectedPages.add(pageNumberToPageIndex(item.pageNumber));
            }
            const nextResults = [...currentResults.slice(0, resultsStartIndex), ...incomingResults];
            const nextUiResults = [...currentUiResults.slice(0, resultsStartIndex), ...incomingResults.map(mapPdfSearchResultToUiMatch)];
            const rebuiltByPage = new Map<TPageIndex, IPdfSearchResult[]>();
            for (const item of nextResults) {
                const pageIndex = pageNumberToPageIndex(item.pageNumber);
                if (!affectedPages.has(pageIndex)) {
                    continue;
                }
                let list = rebuiltByPage.get(pageIndex);
                if (!list) {
                    list = [];
                    rebuiltByPage.set(pageIndex, list);
                }
                list.push(item);
            }
            const nextPageMatches = new Map(pageMatches.value);
            for (const pageIndex of affectedPages) {
                const pageSearchResults = rebuiltByPage.get(pageIndex);
                if (!pageSearchResults || pageSearchResults.length === 0) {
                    nextPageMatches.delete(pageIndex);
                    continue;
                }
                const existing = nextPageMatches.get(pageIndex);
                if (existing && matchesExistingPageMatches(existing, pageSearchResults, query, options)) {
                    continue;
                }
                nextPageMatches.set(
                    pageIndex,
                    createPageMatchEntry(
                        pageIndex,
                        pageSearchResults.map((result) => mapPdfSearchResultToUiPageMatchEntry(result)),
                        query,
                        options,
                    ),
                );
            }
            return {
                changed: true,
                results: nextResults,
                uiResults: nextUiResults,
                pageMatches: nextPageMatches,
            };
        }

        if (areSearchResultListsEqual(currentResults, incomingResults)) {
            return {
                changed: false,
                results: currentResults,
                uiResults: currentUiResults,
                pageMatches: pageMatches.value,
            };
        }
        const nextResults = [...incomingResults];
        const normalized = normalizeSearchResponse(
            {
                results: nextResults,
                truncated: false,
            },
            query,
            options,
            pageMatches.value,
        );
        return {
            changed: true,
            results: nextResults,
            uiResults: normalized.results,
            pageMatches: normalized.pageMatches,
        };
    }

    async function runScheduledSearch(payload: IScheduledPdfSearch): Promise<boolean> {
        try {
            await performSearch(payload);
        } catch (error) {
            if (isCurrentSearchRun(payload.runId, payload.documentRevisionToken)) {
                searchError.value = normalizeSearchError(error);
                results.value = [];
                pageMatches.value = new Map();
                currentResultIndex.value = -1;
                isTruncated.value = false;
                searchProgress.value = undefined;
            }
            BrowserLogger.warn('pdf-search', 'Search failed', {
                query: payload.query,
                error,
            });
        }
        return isCurrentSearchRun(payload.runId, payload.documentRevisionToken) && !searchError.value;
    }

    function scheduleSearch(payload: IScheduledPdfSearch) {
        searchCommand = payload;
        return runScheduledSearch(payload);
    }

    async function cancelActiveSearch() {
        if (!activeRequestId) {
            return;
        }

        const requestIdToCancel = activeRequestId;
        activeRequestId = null;

        try {
            await getSearchCapability().cancel(requestIdToCancel);
        } catch (error) {
            BrowserLogger.debug('pdf-search', 'Failed to cancel active search', {
                requestId: requestIdToCancel,
                error,
            });
        }
    }

    /**
     * Abandons the current run without touching the query, options, or results
     * the user can still see. Leaving the search tab uses this; `clearSearch`
     * stays the explicit "empty the panel" action.
     */
    function cancelSearch() {
        searchRunId += 1;
        void cancelActiveSearch();
        cleanupProgressListener();
        isSearching.value = false;
    }

    async function performSearch(payload: IScheduledPdfSearch) {
        const { runId, query, pdfPath, documentRevisionToken, pageCount, options, resultOffset, direction, targetMatchIndex } = payload;
        if (query.length === 0) {
            return;
        }

        if (!isCurrentSearchRun(runId, documentRevisionToken)) {
            return;
        }

        const requestId = createRequestId('search');

        try {
            isSearching.value = true;
            searchError.value = null;
            submittedSearchQuery.value = query;
            submittedSearchOptions.value = options;
            if (!direction) {
                isTruncated.value = false;
                results.value = [];
                pageMatches.value = new Map();
                currentResultIndex.value = -1;
            }
            cleanupProgressListener();
            if (!direction) {
                searchProgress.value = undefined;
            }

            // Call backend search API
            const api = getSearchCapability();
            const searchId = requestId;
            let streamedResults: IPdfSearchResult[] = [];
            let streamedUiResults: IPdfSearchMatch[] = [];
            activeRequestId = requestId;

            progressCleanup = api.onProgress((progress) => {
                if (!isCurrentSearchRun(runId, documentRevisionToken)) {
                    return;
                }
                if (progress.requestId !== requestId) {
                    return;
                }
                searchProgress.value = {
                    ...(direction ? searchProgress.value : {}),
                    processed: progress.processed,
                    total: progress.total,
                    ...(progress.coverage ? { coverage: progress.coverage } : {}),
                };
                if (progress.canceled) {
                    isSearching.value = false;
                    return;
                }
                if (progress.results && !direction) {
                    const updated = applyStreamedProgressWindow(
                        streamedResults,
                        streamedUiResults,
                        progress.results,
                        progress.resultsStartIndex,
                        query,
                        options,
                    );
                    if (updated.changed) {
                        streamedResults = updated.results;
                        streamedUiResults = updated.uiResults;
                        commitSearchWindow(updated.uiResults, updated.pageMatches, Boolean(progress.truncated), progress.coverage);
                    } else if (progress.truncated !== undefined && isTruncated.value !== Boolean(progress.truncated)) {
                        isTruncated.value = Boolean(progress.truncated);
                    }
                }
            });

            const requestOptions: IPdfSearchRequestOptions = {
                requestId,
                ...options,
                ...(resultOffset === undefined ? {} : { resultOffset }),
            };
            if (documentRevisionToken !== null) {
                requestOptions.documentRevision = documentRevisionToken;
            }
            if (pageCount !== undefined) {
                requestOptions.pageCount = pageCount;
            }

            const response = await api.run(pdfPath, query, requestOptions);

            if (!isCurrentSearchRun(runId, documentRevisionToken)) {
                return;
            }

            BrowserLogger.info('pdf-search', 'Processing search results', {
                resultCount: response.results.length,
                searchId,
                query,
            });
            if (response.canceled) {
                results.value = [];
                pageMatches.value = new Map();
                currentResultIndex.value = -1;
                isTruncated.value = false;
                searchProgress.value = undefined;
                return;
            }
            searchCommand = {
                ...payload,
                completed: true,
            };
            applySearchResponse(response, query, options, direction, targetMatchIndex);
            isTruncated.value = response.truncated;
        } finally {
            const isActiveRequest = activeRequestId === requestId;
            if (isActiveRequest) {
                activeRequestId = null;
            }
            if (isActiveRequest || isCurrentSearchRun(runId, documentRevisionToken)) {
                isSearching.value = false;
                cleanupProgressListener();
            }
        }
    }

    async function search(
        query: string,
        pdfPath: string,
        pageCount?: number,
        options: ISearchMatchOptions = searchOptions.value,
        documentRevisionToken?: TDocumentRevisionToken | null,
    ) {
        searchCommand = null;
        searchQuery.value = query;
        searchOptions.value = {
            matchCase: Boolean(options.matchCase),
            wholeWord: Boolean(options.wholeWord),
            useRegex: Boolean(options.useRegex),
        };
        const resolvedQuery = resolveDocumentSearchQuery(query);

        if (!resolvedQuery) {
            clearSearch();
            return false;
        }

        const runId = ++searchRunId;
        const normalizedDocumentRevisionToken =
            documentRevisionToken === undefined ? getCurrentDocumentRevisionToken() : normalizeDocumentRevisionToken(documentRevisionToken);
        await cancelActiveSearch();
        if (!isCurrentSearchRun(runId, normalizedDocumentRevisionToken)) {
            return false;
        }
        cleanupProgressListener();
        searchProgress.value = undefined;

        const queryError = getDocumentSearchQueryError(resolvedQuery, searchOptions.value);
        if (queryError || resolvedQuery.length < PDF_SEARCH_MIN_QUERY_LENGTH) {
            isSearching.value = false;
            isTruncated.value = false;
            searchError.value = queryError ? t(queryError.key, { count: queryError.count }) : null;
            submittedSearchQuery.value = resolvedQuery;
            submittedSearchOptions.value = { ...searchOptions.value };
            results.value = [];
            pageMatches.value = new Map();
            currentResultIndex.value = -1;
            return false;
        }

        // Mark as searching immediately so the UI doesn't show "No results found" while we're
        // waiting for the backend response.
        isSearching.value = true;
        isTruncated.value = false;
        searchError.value = null;

        const payload = {
            runId,
            query: resolvedQuery,
            pdfPath,
            documentRevisionToken: normalizedDocumentRevisionToken,
            options: { ...searchOptions.value },
        };
        if (pageCount !== undefined) {
            return scheduleSearch({
                ...payload,
                pageCount,
            });
        }
        return scheduleSearch(payload);
    }

    function setSearchOption(key: keyof typeof searchOptions.value, value: boolean) {
        searchOptions.value = {
            ...searchOptions.value,
            [key]: value,
        };
    }

    async function goToResult(direction: TSearchDirection) {
        if (
            isSearching.value ||
            !results.value.length ||
            !searchCommand ||
            !isCurrentSearchRun(searchRunId, searchCommand.documentRevisionToken)
        ) {
            return;
        }
        const nextIndex = currentResultIndex.value + (direction === 'next' ? 1 : -1);
        if (nextIndex >= 0 && nextIndex < results.value.length) {
            setResultIndex(nextIndex);
            return;
        }
        const firstOrdinal = results.value[0]!.matchIndex;
        if (!isTruncated.value && (searchCommand.resultOffset ?? 0) === 0) {
            setResultIndex(direction === 'next' ? 0 : results.value.length - 1);
            return;
        }
        const resultOffset =
            direction === 'next'
                ? isTruncated.value
                    ? results.value.at(-1)!.matchIndex + 1
                    : 0
                : firstOrdinal > 0
                  ? Math.max(0, firstOrdinal - SEARCH_RESULT_LIMIT)
                  : 'last';
        searchCommand = {
            ...searchCommand,
            runId: ++searchRunId,
            resultOffset,
            direction,
            targetMatchIndex: direction === 'previous' && firstOrdinal > 0 ? firstOrdinal - 1 : undefined,
            completed: false,
        };
        await runScheduledSearch(searchCommand);
    }

    function setResultIndex(index: number) {
        if (index >= 0 && index < results.value.length) {
            if (currentResultIndex.value !== index) {
                currentResultIndex.value = index;
            }
            currentResultNavigationId.value += 1;
        }
    }

    function clearSearch() {
        searchCommand = null;
        searchRunId++;
        void cancelActiveSearch();
        cleanupProgressListener();
        searchProgress.value = undefined;
        isSearching.value = false;
        searchQuery.value = '';
        submittedSearchQuery.value = '';
        submittedSearchOptions.value = undefined;
        searchError.value = null;
        results.value = [];
        pageMatches.value = new Map();
        currentResultIndex.value = -1;
        isTruncated.value = false;
    }

    function getMatchesForPage(pageIndex: TPageIndex) {
        return pageMatches.value.get(pageIndex) ?? null;
    }

    /**
     * Runs while the rotated revision is being published, so the current run, if
     * it has not completed, cannot rerun yet: `resetSearchCache` resumes it once
     * that revision is current. The rewrite can end the run first, as canceled,
     * failed or stale; a run that leaving the search tab canceled is no longer
     * current. A started new query keeps the ordinal it selected.
     */
    function adoptPageRotation(documentRevisionToken: TDocumentRevisionToken, pages: readonly number[], rotationDelta: 90 | 180 | 270) {
        const interrupted = searchCommand?.runId === searchRunId && !searchCommand.completed;
        const ordinal = !searchCommand?.direction ? currentResult.value?.matchIndex : undefined;
        cancelSearch();
        if (!searchCommand) {
            return;
        }
        const command = {
            ...searchCommand,
            runId: searchRunId,
            documentRevisionToken,
        };
        searchCommand = command;
        const rotatedPages = new Set(pages.map((page) => page - 1));
        const rotate = <T extends Pick<IPdfSearchMatch, 'rotation'>>(match: T): T => ({
            ...match,
            rotation: normalizePdfViewRotation((match.rotation ?? 0) + rotationDelta),
        });
        results.value = results.value.map((match) => (rotatedPages.has(match.pageIndex) ? rotate(match) : match));
        const rotatedMatches = new Map(pageMatches.value);
        for (const pageIndex of rotatedPages) {
            const data = rotatedMatches.get(pageIndex);
            if (!data) {
                continue;
            }
            const rotated = {
                ...data,
                matches: data.matches.map(rotate),
            };
            rotatedMatches.set(pageIndex, {
                ...rotated,
                signatureToken: buildPageMatchSignatureToken(rotated),
            });
        }
        pageMatches.value = rotatedMatches;
        if (currentResult.value && rotatedPages.has(currentResult.value.pageIndex)) {
            currentResultNavigationId.value += 1;
        }
        if (!interrupted) {
            return;
        }
        isSearching.value = true;
        const resumed =
            ordinal === undefined
                ? command
                : {
                      ...command,
                      direction: 'next' as const,
                      targetMatchIndex: ordinal,
                  };
        resumeInterruptedSearch = () => void runScheduledSearch(resumed);
    }

    function resetSearchCache() {
        if (!searchCommand || searchCommand.documentRevisionToken !== getCurrentDocumentRevisionToken()) {
            clearSearch();
        }
        void Promise.resolve(getSearchCapability().resetCache()).catch((error) => {
            BrowserLogger.debug('pdf-search', 'Failed to reset search cache', error);
        });
        const resume = resumeInterruptedSearch;
        resumeInterruptedSearch = null;
        resume?.();
    }

    tryOnScopeDispose(cancelSearch);

    return {
        searchQuery,
        submittedSearchQuery,
        submittedSearchOptions,
        searchOptions,
        results,
        pageMatches,
        currentResultIndex,
        currentResultNavigationId,
        currentResult,
        isSearching,
        searchError,
        searchProgress,
        hasPartialResults,
        totalMatches,
        currentMatch,
        isTruncated,
        minQueryLength: PDF_SEARCH_MIN_QUERY_LENGTH,
        search,
        setSearchOption,
        goToResult,
        setResultIndex,
        cancelSearch,
        clearSearch,
        resetSearchCache,
        adoptPageRotation,
        getMatchesForPage,
    };
};
