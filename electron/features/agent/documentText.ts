import type { BrowserWindow } from 'electron';
import type { ISearchMatchOptions } from '@pdf-core';
import { validateSearchQuery } from '@pdf-core';
import type { IAgentTabSnapshot } from '@contracts/agent';
import { normalizeOptionalSearchPageCount } from '@contracts/search';
import type { ISearchIndexCoverage } from '@contracts/searchIndexWire';
import {
    ensureSearchIndex,
    pdfSearchDocument,
    readPdfPageTexts,
    resolveSearchablePdfPath,
    searchExistingIndex,
    searchIndexedDocument,
    searchPdfPages,
    type IPageText,
} from '@electron/features/search/public';
import { assertWorkingCopyRevisionCurrent, getWorkingCopyRevision } from '@electron/file-access/documentStore';

export interface IAgentDocumentSearchOptions extends ISearchMatchOptions {
    query: string;
    maxResults?: number;
    offset?: number;
    pages?: number[];
}

export interface IAgentDocumentPageReadOptions {
    pages: number[];
    maxCharsPerPage?: number;
    charOffset?: number;
}

export interface IAgentDocumentTextOperationInput<TOptions> {
    tab: IAgentTabSnapshot;
    options: TOptions;
}

const DEFAULT_SEARCH_RESULT_LIMIT = 25;
const MAX_SEARCH_RESULT_LIMIT = 100;
const MAX_BOUNDED_SEARCH_PAGES = 50;
const DEFAULT_PAGE_TEXT_CHARS = 6000;
const MAX_PAGE_TEXT_CHARS = 30000;
const MAX_MISSING_PAGE_SAMPLE = 80;

function normalizePositiveInteger(value: number | null | undefined, fallback: number, max: number) {
    if (typeof value !== 'number' || !Number.isFinite(value)) {
        return fallback;
    }
    return Math.min(max, Math.max(1, Math.trunc(value)));
}

function normalizeNonNegativeInteger(value: number | null | undefined) {
    if (typeof value !== 'number' || !Number.isFinite(value)) {
        return 0;
    }
    return Math.max(0, Math.trunc(value));
}

function sliceUtf16Safe(text: string, startOffset: number, maxUnits: number) {
    const clampedStart = Math.min(text.length, Math.max(0, startOffset));
    const safeStart =
        clampedStart > 0 &&
        clampedStart < text.length &&
        text.charCodeAt(clampedStart - 1) >= 0xd800 &&
        text.charCodeAt(clampedStart - 1) <= 0xdbff &&
        text.charCodeAt(clampedStart) >= 0xdc00 &&
        text.charCodeAt(clampedStart) <= 0xdfff
            ? clampedStart + 1
            : clampedStart;
    const end = Math.min(text.length, safeStart + maxUnits);
    if (end >= text.length) {
        return { start: safeStart, end: text.length, slice: text.slice(safeStart) };
    }
    const lastCodeUnit = end > safeStart ? text.charCodeAt(end - 1) : 0;
    const nextCodeUnit = text.charCodeAt(end);
    const safeEnd = lastCodeUnit >= 0xd800 && lastCodeUnit <= 0xdbff && nextCodeUnit >= 0xdc00 && nextCodeUnit <= 0xdfff ? end - 1 : end;
    return { start: safeStart, end: safeEnd, slice: text.slice(safeStart, safeEnd) };
}

function getTabPageCount(tab: IAgentTabSnapshot) {
    return typeof tab.totalPages === 'number' && tab.totalPages > 0 ? normalizeOptionalSearchPageCount(tab.totalPages) : undefined;
}

function getAgentTabPdfPath(tab: IAgentTabSnapshot) {
    if (tab.kind !== 'pdf') {
        throw new Error(`Tab ${tab.tabId} is a ${tab.kind} document. Convert it to PDF before text search.`);
    }
    const path = tab.documentIdentity?.documentRef?.trim() || tab.originalPath?.trim();
    if (!path) {
        throw new Error(`Tab ${tab.tabId} does not expose a readable PDF path.`);
    }
    return path;
}

async function resolveAgentDocument(window: BrowserWindow, tab: IAgentTabSnapshot, signal?: AbortSignal) {
    const requestedPath = getAgentTabPdfPath(tab);
    const resolvedPdfPath = await resolveSearchablePdfPath(requestedPath, window.webContents.id, signal);
    if (!resolvedPdfPath) {
        throw new Error('The PDF is not available to the EVB search index yet.');
    }
    const expectedIdentity = tab.documentIdentity ?? null;
    if (expectedIdentity) {
        await assertWorkingCopyRevisionCurrent(resolvedPdfPath, expectedIdentity.token, window.webContents.id);
    }
    const documentRevision = expectedIdentity?.token ?? (await getWorkingCopyRevision(resolvedPdfPath, window.webContents.id)).token;
    return {
        requestedPath,
        resolvedPdfPath,
        document: pdfSearchDocument(resolvedPdfPath, documentRevision),
    };
}

function buildTextStatus(coverage: ISearchIndexCoverage) {
    const { pageCount } = coverage;
    const scannedPageCount = Math.min(pageCount, coverage.pagesScanned);
    const textPageCount = Math.min(scannedPageCount, coverage.pagesWritten);
    const scanComplete = !coverage.truncated && coverage.pagesScanned >= pageCount;
    return {
        status:
            pageCount === 0
                ? ('unknown' as const)
                : textPageCount === pageCount && !coverage.incompleteText
                  ? ('complete' as const)
                  : textPageCount === 0
                    ? ('none' as const)
                    : ('partial' as const),
        pageCount,
        textPageCount,
        missingTextPageCount: Math.max(0, scannedPageCount - textPageCount),
        missingTextPageSample: coverage.missingTextPageSample,
        scanComplete,
        pagesScanned: coverage.pagesScanned,
        coverage: pageCount > 0 ? textPageCount / pageCount : 0,
        coverageScope: 'document' as const,
    };
}

function buildRequestedPagesTextStatus(pageTexts: readonly IPageText[], requestedPages: number[]) {
    const missingTextPages = pageTexts.filter((page) => page.text.trim().length === 0).map((page) => page.pageNumber);
    const textPageCount = pageTexts.length - missingTextPages.length;
    return {
        status:
            textPageCount === pageTexts.length && !pageTexts.some((page) => page.incompleteText)
                ? ('complete' as const)
                : textPageCount === 0
                  ? ('none' as const)
                  : ('partial' as const),
        textPageCount,
        missingTextPages,
        missingTextPageSample: missingTextPages.slice(0, MAX_MISSING_PAGE_SAMPLE),
        coverage: pageTexts.length > 0 ? textPageCount / pageTexts.length : 0,
        coverageScope: 'requested-pages' as const,
        inspectedPages: requestedPages,
        recommendation: 'This is a bounded page probe. Treat it as local evidence, not full-document OCR coverage.',
    };
}

function createTextRecommendations(textStatus: ReturnType<typeof buildTextStatus>) {
    if (!textStatus.scanComplete || (textStatus.status !== 'partial' && textStatus.status !== 'none')) {
        return [];
    }
    return [
        {
            id: 'ocr_all_pages',
            title: 'OCR all pages',
            reason:
                textStatus.status === 'none'
                    ? 'No searchable page text was found, so document search and page reading will be unreliable until OCR is run.'
                    : 'Some text could not be searched. OCR can recover text from page images.',
            toolName: 'ocr.start',
        },
    ];
}

function mapReadPageTextsOrThrow(readPages: readonly IPageText[], requestedPages: readonly number[]): IPageText[] {
    const extracted = new Map<number, IPageText>();
    for (const page of readPages) {
        if (page.overBudget === true) {
            throw new RangeError(`Page ${page.pageNumber} text exceeds the extraction size budget; request fewer or smaller pages.`);
        }
        extracted.set(page.pageNumber, page);
    }
    return requestedPages.map((pageNumber) => extracted.get(pageNumber) ?? { pageNumber, text: '' });
}

export async function inspectAgentDocumentText(
    window: BrowserWindow,
    input: IAgentDocumentTextOperationInput<Record<never, never>>,
    signal?: AbortSignal,
) {
    const { requestedPath, resolvedPdfPath, document } = await resolveAgentDocument(window, input.tab, signal);
    const textStatus = buildTextStatus(await ensureSearchIndex(document, signal === undefined ? {} : { signal }));
    return {
        tabId: input.tab.tabId,
        fileName: input.tab.fileName,
        originalPath: input.tab.originalPath,
        requestedPath,
        resolvedPdfPath,
        textStatus,
        recommendations: createTextRecommendations(textStatus),
    };
}

export async function searchAgentDocument(
    window: BrowserWindow,
    input: IAgentDocumentTextOperationInput<IAgentDocumentSearchOptions>,
    signal?: AbortSignal,
) {
    const query = input.options.query.trim();
    if (!query) {
        throw new Error('query is required.');
    }
    const options = {
        matchCase: Boolean(input.options.matchCase),
        wholeWord: Boolean(input.options.wholeWord),
        useRegex: Boolean(input.options.useRegex),
    };
    validateSearchQuery(query, options);
    const maxResults = normalizePositiveInteger(input.options.maxResults, DEFAULT_SEARCH_RESULT_LIMIT, MAX_SEARCH_RESULT_LIMIT);
    const offset = normalizeNonNegativeInteger(input.options.offset);
    const pageCount = getTabPageCount(input.tab);
    const pages = input.options.pages
        ? Array.from(new Set(input.options.pages.map((page) => Math.trunc(page))))
              .filter((page) => page >= 1 && (pageCount === undefined || page <= pageCount))
              .sort((left, right) => left - right)
        : undefined;
    if (input.options.pages !== undefined && (!pages || pages.length === 0)) {
        throw new Error(
            pageCount === undefined
                ? 'No requested pages were positive integers.'
                : `No requested pages are within the document's 1-${pageCount} page range.`,
        );
    }
    const { requestedPath, resolvedPdfPath, document } = await resolveAgentDocument(window, input.tab, signal);
    const searchContext = signal === undefined ? {} : { signal };
    const scopedQueryOptions = {
        ...options,
        ...(pages && pages.length > 0 ? { pages } : {}),
    };

    if (pages && pages.length > 0 && pages.length <= MAX_BOUNDED_SEARCH_PAGES) {
        const existing = await searchExistingIndex(document, query, scopedQueryOptions, searchContext);
        if (existing !== null) {
            const results = existing.results.slice(offset, offset + maxResults);
            const toolTruncated = offset + results.length < existing.results.length;
            return {
                tabId: input.tab.tabId,
                fileName: input.tab.fileName,
                originalPath: input.tab.originalPath,
                requestedPath,
                resolvedPdfPath,
                query,
                options: scopedQueryOptions,
                results,
                offset,
                nextOffset: toolTruncated ? offset + results.length : null,
                returnedResults: results.length,
                totalAvailableResults: existing.results.length,
                truncated: existing.truncated || toolTruncated,
                searchTruncated: existing.truncated,
                toolTruncated,
                textStatus: buildTextStatus(existing.coverage),
            };
        }

        const readPages = await readPdfPageTexts(resolvedPdfPath, pages, signal, { visiblePageOnly: true });
        const pageTexts = mapReadPageTextsOrThrow(readPages, pages);
        const boundedResponse = await searchPdfPages(document, pageTexts, query, scopedQueryOptions, searchContext);
        const results = boundedResponse.results.slice(offset, offset + maxResults);
        const toolTruncated = offset + results.length < boundedResponse.results.length;
        return {
            tabId: input.tab.tabId,
            fileName: input.tab.fileName,
            originalPath: input.tab.originalPath,
            requestedPath,
            resolvedPdfPath,
            query,
            options: scopedQueryOptions,
            results,
            offset,
            nextOffset: toolTruncated ? offset + results.length : null,
            returnedResults: results.length,
            totalAvailableResults: boundedResponse.results.length,
            truncated: boundedResponse.truncated || toolTruncated,
            searchTruncated: boundedResponse.truncated,
            toolTruncated,
            textStatus: buildRequestedPagesTextStatus(pageTexts, pages),
        };
    }

    const response = await searchIndexedDocument(document, query, scopedQueryOptions, searchContext);
    const results = response.results.slice(offset, offset + maxResults);
    const toolTruncated = offset + results.length < response.results.length;
    return {
        tabId: input.tab.tabId,
        fileName: input.tab.fileName,
        originalPath: input.tab.originalPath,
        requestedPath,
        resolvedPdfPath,
        query,
        options: scopedQueryOptions,
        results,
        offset,
        nextOffset: toolTruncated ? offset + results.length : null,
        returnedResults: results.length,
        totalAvailableResults: response.results.length,
        truncated: response.truncated || toolTruncated,
        searchTruncated: response.truncated,
        toolTruncated,
        textStatus: buildTextStatus(response.coverage),
    };
}

function buildPageTextResponse(page: IPageText, maxCharsPerPage: number, charOffset: number) {
    const normalizedText = page.text.replace(/\r\n?/g, '\n').trim();
    const { start, end, slice } = sliceUtf16Safe(normalizedText, charOffset, maxCharsPerPage);
    const truncated = end < normalizedText.length;
    return {
        page: page.pageNumber,
        hasText: normalizedText.length > 0,
        ...(page.textUnavailable ? { textUnavailable: true } : {}),
        ...(page.incompleteText ? { incompleteText: true } : {}),
        textLength: normalizedText.length,
        charOffset: start,
        returnedChars: slice.length,
        nextCharOffset: truncated ? end : null,
        truncated,
        source: 'direct-pdf' as const,
        text: slice,
    };
}

export async function readAgentDocumentPages(
    window: BrowserWindow,
    input: IAgentDocumentTextOperationInput<IAgentDocumentPageReadOptions>,
    signal?: AbortSignal,
) {
    const { requestedPath, resolvedPdfPath } = await resolveAgentDocument(window, input.tab, signal);
    const pageCount = getTabPageCount(input.tab);
    const maxCharsPerPage = normalizePositiveInteger(input.options.maxCharsPerPage, DEFAULT_PAGE_TEXT_CHARS, MAX_PAGE_TEXT_CHARS);
    const charOffset = normalizeNonNegativeInteger(input.options.charOffset);
    const requestedPages = Array.from(new Set(input.options.pages.map((page) => Math.trunc(page))))
        .filter((page) => page >= 1 && (pageCount === undefined || page <= pageCount))
        .sort((left, right) => left - right);
    if (requestedPages.length === 0) {
        throw new Error(
            pageCount === undefined
                ? 'No requested pages were positive integers.'
                : `No requested pages are within the document's 1-${pageCount} page range.`,
        );
    }
    const readPages = await readPdfPageTexts(resolvedPdfPath, requestedPages, signal);
    const pageTexts = mapReadPageTextsOrThrow(readPages, requestedPages);
    return {
        tabId: input.tab.tabId,
        fileName: input.tab.fileName,
        originalPath: input.tab.originalPath,
        requestedPath,
        resolvedPdfPath,
        pageCount: pageCount ?? requestedPages.at(-1) ?? 0,
        source: 'direct-pdf' as const,
        pages: pageTexts.map((page) => buildPageTextResponse(page, maxCharsPerPage, charOffset)),
        textStatus: buildRequestedPagesTextStatus(pageTexts, requestedPages),
    };
}
