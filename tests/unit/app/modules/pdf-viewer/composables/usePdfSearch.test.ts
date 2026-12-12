import { requireEpochMs } from '@contracts/timestamps';
import { requirePageIndex } from '@contracts/pageNumbers';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { encodeSerializableErrorEnvelope } from '@contracts/serializableError';
import type { IPdfSearchRequestOptions, ISearchErrorEnvelope } from '@contracts/search';
import { isReactive, ref, type Ref } from 'vue';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { usePdfSearch } from '@app/modules/pdf-viewer/runtime/composables/usePdfSearch';

interface IPdfSearchTestExcerpt {
    after: string;
    before: string;
    match: string;
}

interface IPdfSearchBackendMatch {
    endOffset: number;
    excerpt?: IPdfSearchTestExcerpt;
    matchIndex: number;
    pageMatchIndex: number;
    pageNumber: number;
    startOffset: number;
}

interface IPdfSearchTestProgress {
    processed: number;
    requestId: string;
    results?: IPdfSearchBackendMatch[];
    resultsStartIndex?: number;
    total: number;
    canceled?: boolean;
    truncated?: boolean;
}

interface IPdfSearchRunOptions {
    resultOffset?: IPdfSearchRequestOptions['resultOffset'];
    documentRevision?: string;
    pageCount?: number;
    requestId: string;
}

interface IPdfSearchRunResult {
    results: unknown[];
    truncated: boolean;
    canceled?: boolean;
    coverage?: {
        pageCount: number;
        pagesScanned: number;
        pagesWritten: number;
        truncated: boolean;
        missingTextPageSample: number[];
    };
}

const mockSearch = {
    onProgress: vi.fn<(listener: (progress: IPdfSearchTestProgress) => void) => () => void>(),
    run: vi.fn<(pdfPath: string, query: string, options: IPdfSearchRunOptions) => Promise<IPdfSearchRunResult>>(),
    cancel: vi.fn<(requestId?: string) => Promise<{ canceled: boolean }>>(),
    resetCache: vi.fn<() => Promise<boolean>>(),
};
const platformApi = createElectronPlatformApiFixture({
    search: {
        onProgress: mockSearch.onProgress as never,
        run: mockSearch.run as never,
        cancel: mockSearch.cancel as never,
        resetCache: mockSearch.resetCache as never,
    },
});
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));
vi.mock('#imports', () => ({ useTypedI18n: () => ({ t: (key: string) => key }) }));

type TPdfSearchApi = ReturnType<typeof usePdfSearch>;

async function createPdfSearch(options?: {
    documentRevisionToken?: Ref<TDocumentRevisionToken | null>;
}): Promise<
    Omit<TPdfSearchApi, 'getMatchesForPage'> & { getMatchesForPage: (pageIndex: number) => ReturnType<TPdfSearchApi['getMatchesForPage']> }
> {
    const search = usePdfSearch(options);
    return {
        ...search,
        getMatchesForPage: (pageIndex: number) => search.getMatchesForPage(requirePageIndex(pageIndex)),
    };
}

describe('usePdfSearch', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        vi.clearAllMocks();
        mockSearch.onProgress.mockReturnValue(vi.fn());
        mockSearch.run.mockResolvedValue({
            results: [],
            truncated: false,
        });
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('presents invalid regex as a correctable query error', async () => {
        const search = await createPdfSearch();
        const operation = search.search('[', '/tmp/work.pdf', 1, { useRegex: true });
        await vi.advanceTimersByTimeAsync(0);
        expect(await operation).toBe(false);
        expect(search.searchError.value).toBe('searchResults.invalidRegex:{"count":512}');
        expect(search.results.value).toEqual([]);
    });

    it('preserves leading and trailing spaces inside an explicitly quoted query', async () => {
        const search = await createPdfSearch();

        const promise = search.search('  " a "  ', '/tmp/work.pdf');
        await vi.advanceTimersByTimeAsync(0);
        await promise;

        expect(mockSearch.run).toHaveBeenCalledWith('/tmp/work.pdf', ' a ', expect.any(Object));
        expect(search.submittedSearchQuery.value).toBe(' a ');
    });

    it('keeps an unquoted whitespace-only query empty', async () => {
        const search = await createPdfSearch();

        const applied = await search.search(' \t\n', '/tmp/work.pdf');

        expect(applied).toBe(false);
        expect(mockSearch.run).not.toHaveBeenCalled();
        expect(search.submittedSearchQuery.value).toBe('');
    });

    it('replaces the previous submitted query with a single-character search', async () => {
        mockSearch.run.mockResolvedValue({
            results: [
                {
                    pageNumber: 1,
                    pageMatchIndex: 0,
                    matchIndex: 0,
                    startOffset: 0,
                    endOffset: 5,
                },
            ],
            truncated: false,
        });
        const search = await createPdfSearch();

        const firstSearch = search.search('alpha', '/tmp/work.pdf');
        await vi.advanceTimersByTimeAsync(0);
        await firstSearch;

        expect(search.submittedSearchQuery.value).toBe('alpha');
        expect(search.results.value).toHaveLength(1);

        mockSearch.run.mockResolvedValue({
            results: [],
            truncated: false,
        });
        const nextSearch = search.search('a', '/tmp/work.pdf');
        await vi.advanceTimersByTimeAsync(0);
        const applied = await nextSearch;

        expect(applied).toBe(true);
        expect(search.submittedSearchQuery.value).toBe('a');
        expect(search.results.value).toEqual([]);
    });

    it('maps backend matches to result and page match state', async () => {
        const progressUnsubscribe = vi.fn();
        let progressListener: ((progress: { requestId: string; processed: number; total: number }) => void) | null = null;

        mockSearch.onProgress.mockImplementation((listener) => {
            progressListener = listener;
            return progressUnsubscribe;
        });

        mockSearch.run.mockImplementation(async (_pdfPath, _query, options) => {
            progressListener?.({
                requestId: options.requestId,
                processed: 3,
                total: 10,
            });

            return {
                results: [
                    {
                        pageNumber: 2,
                        pageMatchIndex: 1,
                        matchIndex: 11,
                        startOffset: 20,
                        endOffset: 24,
                        excerpt: {
                            before: 'before',
                            match: 'term',
                            after: 'after',
                        },
                    },
                    {
                        pageNumber: 2,
                        pageMatchIndex: 2,
                        matchIndex: 12,
                        startOffset: 30,
                        endOffset: 35,
                        excerpt: {
                            before: 'before2',
                            match: 'term',
                            after: 'after2',
                        },
                    },
                ],
                truncated: true,
            };
        });
        const search = await createPdfSearch();

        const promise = search.search('term', '/tmp/work.pdf', 10);
        await vi.advanceTimersByTimeAsync(0);
        const applied = await promise;

        expect(applied).toBe(true);
        expect(search.isSearching.value).toBe(false);
        expect(search.totalMatches.value).toBe(2);
        expect(search.currentMatch.value).toBe(1);
        expect(search.currentResultNavigationId.value).toBe(1);
        expect(search.currentResult.value).toEqual(
            expect.objectContaining({
                pageIndex: 1,
                pageMatchIndex: 1,
                matchIndex: 11,
                startOffset: 20,
                endOffset: 24,
            }),
        );
        expect(search.isTruncated.value).toBe(true);
        expect(search.searchProgress.value).toBeUndefined();
        expect(progressUnsubscribe).toHaveBeenCalledOnce();

        const matchesForPage = search.getMatchesForPage(1);
        expect(matchesForPage).not.toBeNull();
        expect(matchesForPage?.searchQuery).toBe('term');
        expect(matchesForPage?.matches).toEqual([
            {
                matchIndex: 11,
                pageMatchIndex: 1,
                start: 20,
                end: 24,
            },
            {
                matchIndex: 12,
                pageMatchIndex: 2,
                start: 30,
                end: 35,
            },
        ]);
    });

    it('shows streamed matches before the backend finishes the full document search', async () => {
        let progressListener:
            | ((progress: {
                  requestId: string;
                  processed: number;
                  total: number;
                  results?: Array<{
                      pageNumber: number;
                      pageMatchIndex: number;
                      matchIndex: number;
                      startOffset: number;
                      endOffset: number;
                  }>;
                  truncated?: boolean;
              }) => void)
            | null = null;
        let resolveSearch: (value: { results: unknown[]; truncated: boolean }) => void = () => {};

        mockSearch.onProgress.mockImplementation((listener) => {
            progressListener = listener;
            return vi.fn();
        });
        mockSearch.run.mockImplementation(
            async (_pdfPath, _query, options) =>
                new Promise((resolve) => {
                    progressListener?.({
                        requestId: options.requestId,
                        processed: 3,
                        total: 928,
                        results: [
                            {
                                pageNumber: 3,
                                pageMatchIndex: 0,
                                matchIndex: 0,
                                startOffset: 8,
                                endOffset: 12,
                            },
                        ],
                        truncated: false,
                    });
                    resolveSearch = resolve;
                }),
        );
        const search = await createPdfSearch();

        const promise = search.search('араб', '/tmp/work.pdf', 928);
        await vi.advanceTimersByTimeAsync(0);

        expect(search.isSearching.value).toBe(true);
        expect(search.hasPartialResults.value).toBe(true);
        expect(search.totalMatches.value).toBe(1);
        expect(search.currentResult.value).toEqual(
            expect.objectContaining({
                pageIndex: 2,
                startOffset: 8,
                endOffset: 12,
            }),
        );
        expect(search.currentResultNavigationId.value).toBe(1);

        resolveSearch({
            results: [],
            truncated: false,
        });
        await promise;
        expect(search.isSearching.value).toBe(false);
        expect(search.hasPartialResults.value).toBe(false);
    });

    it('accumulates streamed result deltas by start index', async () => {
        let requestId = '';
        let progressListener: (progress: IPdfSearchTestProgress) => void = () => {
            throw new Error('Progress listener was not registered');
        };
        let resolveSearch: (value: { results: IPdfSearchBackendMatch[]; truncated: boolean }) => void = () => {};
        const firstResult: IPdfSearchBackendMatch = {
            pageNumber: 2,
            pageMatchIndex: 0,
            matchIndex: 0,
            startOffset: 10,
            endOffset: 15,
        };
        const secondResult: IPdfSearchBackendMatch = {
            pageNumber: 5,
            pageMatchIndex: 0,
            matchIndex: 1,
            startOffset: 30,
            endOffset: 35,
        };

        mockSearch.onProgress.mockImplementation((listener) => {
            progressListener = listener;
            return vi.fn();
        });
        mockSearch.run.mockImplementation(async (_pdfPath, _query, options) => {
            requestId = options.requestId;
            return new Promise((resolve) => {
                resolveSearch = resolve;
            });
        });
        const search = await createPdfSearch();

        const promise = search.search('alpha', '/tmp/work.pdf', 928);
        await vi.advanceTimersByTimeAsync(0);

        progressListener({
            requestId,
            processed: 2,
            total: 928,
            results: [firstResult],
            resultsStartIndex: 0,
            truncated: false,
        });
        progressListener({
            requestId,
            processed: 5,
            total: 928,
            results: [secondResult],
            resultsStartIndex: 1,
            truncated: false,
        });

        expect(search.totalMatches.value).toBe(2);
        expect(search.results.value).toEqual([
            expect.objectContaining({
                pageIndex: 1,
                matchIndex: 0,
            }),
            expect.objectContaining({
                pageIndex: 4,
                matchIndex: 1,
            }),
        ]);
        expect(search.getMatchesForPage(1)?.matches).toEqual([
            {
                pageMatchIndex: 0,
                matchIndex: 0,
                start: 10,
                end: 15,
            },
        ]);
        expect(search.getMatchesForPage(4)?.matches).toEqual([
            {
                pageMatchIndex: 0,
                matchIndex: 1,
                start: 30,
                end: 35,
            },
        ]);

        resolveSearch({
            results: [firstResult, secondResult],
            truncated: false,
        });
        await promise;
    });

    it('preserves the active match target when streamed batches insert earlier results', async () => {
        let requestId = '';
        let progressListener: (progress: {
            requestId: string;
            processed: number;
            total: number;
            results?: Array<{
                pageNumber: number;
                pageMatchIndex: number;
                matchIndex: number;
                startOffset: number;
                endOffset: number;
            }>;
            truncated?: boolean;
        }) => void = () => {
            throw new Error('Progress listener was not registered');
        };
        let resolveSearch: (value: {
            results: Array<{
                pageNumber: number;
                pageMatchIndex: number;
                matchIndex: number;
                startOffset: number;
                endOffset: number;
            }>;
            truncated: boolean;
        }) => void = () => {};

        const initiallyVisibleResult = {
            pageNumber: 8,
            pageMatchIndex: 0,
            matchIndex: 3,
            startOffset: 40,
            endOffset: 45,
        };
        const earlierDiscoveredResult = {
            pageNumber: 6,
            pageMatchIndex: 0,
            matchIndex: 0,
            startOffset: 12,
            endOffset: 17,
        };

        mockSearch.onProgress.mockImplementation((listener) => {
            progressListener = listener;
            return vi.fn();
        });
        mockSearch.run.mockImplementation(async (_pdfPath, _query, options) => {
            requestId = options.requestId;
            return new Promise((resolve) => {
                resolveSearch = resolve;
            });
        });
        const search = await createPdfSearch();

        const promise = search.search('alpha', '/tmp/work.pdf', 928);
        await vi.advanceTimersByTimeAsync(0);

        progressListener({
            requestId,
            processed: 8,
            total: 928,
            results: [initiallyVisibleResult],
            truncated: false,
        });

        expect(search.currentResult.value).toEqual(
            expect.objectContaining({
                pageIndex: 7,
                matchIndex: 3,
            }),
        );
        expect(search.currentResultNavigationId.value).toBe(1);

        progressListener({
            requestId,
            processed: 12,
            total: 928,
            results: [earlierDiscoveredResult, initiallyVisibleResult],
            truncated: false,
        });

        expect(search.currentResultIndex.value).toBe(1);
        expect(search.currentResult.value).toEqual(
            expect.objectContaining({
                pageIndex: 7,
                matchIndex: 3,
            }),
        );
        expect(search.currentResultNavigationId.value).toBe(1);

        resolveSearch({
            results: [earlierDiscoveredResult, initiallyVisibleResult],
            truncated: false,
        });
        await promise;

        expect(search.currentResultIndex.value).toBe(1);
        expect(search.currentResultNavigationId.value).toBe(1);
    });

    it('traverses bounded windows using the submitted query and discards a stale continuation', async () => {
        const revision = ref(requireDocumentRevisionToken('first-revision'));
        let delayed: ((response: IPdfSearchRunResult) => void) | undefined;
        mockSearch.run.mockImplementation(async (_path, query, options) => {
            expect(query).toBe('alpha');
            if (delayed) {
                return new Promise<IPdfSearchRunResult>((resolve) => {
                    delayed = resolve;
                });
            }
            const start = options.resultOffset === 'last' ? 62 : (options.resultOffset ?? 0);
            return {
                results: Array.from({ length: Math.min(500, 562 - start) }, (_, index) => {
                    const ordinal = start + index;
                    return {
                        pageNumber: ordinal < 560 ? 1 : ordinal === 560 ? 64 : 80,
                        pageMatchIndex: ordinal < 560 ? ordinal : 0,
                        matchIndex: ordinal,
                        startOffset: ordinal * 6,
                        endOffset: ordinal * 6 + 5,
                    };
                }),
                truncated: start + 500 < 562,
            };
        });
        const search = await createPdfSearch({ documentRevisionToken: revision });
        const initial = search.search('alpha', '/tmp/work.pdf');
        await vi.advanceTimersByTimeAsync(0);
        await initial;
        search.setResultIndex(499);
        search.searchQuery.value = 'unsubmitted draft';
        delayed = () => {};
        const canceled = search.goToResult('next');
        search.cancelSearch();
        delayed?.({
            results: [],
            truncated: false,
        });
        await canceled;
        delayed = undefined;
        expect(search.results.value).toHaveLength(500);
        expect(search.currentResult.value?.matchIndex).toBe(499);
        expect(search.isTruncated.value).toBe(true);
        await search.goToResult('next');
        expect(search.results.value).toHaveLength(62);
        expect(search.currentResult.value).toMatchObject({
            matchIndex: 500,
            pageMatchIndex: 500,
        });
        await search.goToResult('previous');
        expect(search.results.value).toHaveLength(500);
        expect(search.currentResult.value?.matchIndex).toBe(499);
        search.setResultIndex(0);
        await search.goToResult('previous');
        expect(search.currentResult.value).toMatchObject({
            matchIndex: 561,
            pageIndex: 79,
        });
        search.setResultIndex(0);
        await search.goToResult('previous');
        expect(search.currentResult.value?.matchIndex).toBe(61);
        delayed = () => {};
        search.setResultIndex(499);
        const stale = search.goToResult('next');
        revision.value = requireDocumentRevisionToken('second-revision');
        search.clearSearch();
        delayed?.({
            results: [
                {
                    pageNumber: 80,
                    pageMatchIndex: 0,
                    matchIndex: 561,
                    startOffset: 0,
                    endOffset: 5,
                },
            ],
            truncated: false,
        });
        await stale;
        expect(search.results.value).toEqual([]);
        expect(search.currentResult.value).toBeNull();
    });

    it('invalidates the active run before awaiting backend cancellation', async () => {
        let firstRequestId = '';
        let resolveFirstSearch: (value: {
            results: Array<{
                pageNumber: number;
                pageMatchIndex: number;
                matchIndex: number;
                startOffset: number;
                endOffset: number;
            }>;
            truncated: boolean;
        }) => void = () => {};
        let resolveCancel: () => void = () => {};

        mockSearch.run.mockImplementation(async (_pdfPath, query, options) => {
            if (query === 'beta') {
                return {
                    results: [],
                    truncated: false,
                };
            }

            firstRequestId = options.requestId;
            return new Promise((resolve) => {
                resolveFirstSearch = resolve;
            });
        });
        mockSearch.cancel.mockImplementation(
            async () =>
                new Promise<{ canceled: boolean }>((resolve) => {
                    resolveCancel = () => resolve({ canceled: true });
                }),
        );
        const search = await createPdfSearch();

        const firstSearch = search.search('alpha', '/tmp/work.pdf');
        await vi.advanceTimersByTimeAsync(0);
        expect(mockSearch.run).toHaveBeenCalledOnce();

        const secondSearch = search.search('beta', '/tmp/work.pdf');
        await vi.waitFor(() => {
            expect(mockSearch.cancel).toHaveBeenCalledWith(firstRequestId);
        });

        resolveFirstSearch({
            results: [
                {
                    pageNumber: 1,
                    pageMatchIndex: 0,
                    matchIndex: 0,
                    startOffset: 1,
                    endOffset: 6,
                },
            ],
            truncated: false,
        });
        await firstSearch;

        expect(search.results.value).toEqual([]);
        expect(search.isSearching.value).toBe(true);

        resolveCancel();
        await vi.advanceTimersByTimeAsync(0);
        await secondSearch;
    });

    it('surfaces a localized search error when backend search fails', async () => {
        mockSearch.run.mockRejectedValue(new Error('ERR_BROWSER_SEARCH_TOO_LARGE'));
        const search = await createPdfSearch();

        const promise = search.search('alpha', '/tmp/work.pdf');
        await vi.advanceTimersByTimeAsync(0);
        const applied = await promise;

        expect(applied).toBe(false);
        expect(search.searchError.value).toBe('errors.search.browserTooLarge');
        expect(search.results.value).toEqual([]);
        expect(search.isSearching.value).toBe(false);
    });

    it('surfaces a typed search message from message-only IPC serialization', async () => {
        const envelope: ISearchErrorEnvelope = {
            code: 'SEARCH_PATH_DENIED',
            message: 'Search path denied',
            retryable: false,
            details: { timestamp: requireEpochMs(123) },
        };
        mockSearch.run.mockRejectedValue(new Error(encodeSerializableErrorEnvelope(envelope)));
        const search = await createPdfSearch();

        const promise = search.search('alpha', '/tmp/work.pdf');
        await vi.advanceTimersByTimeAsync(0);

        await expect(promise).resolves.toBe(false);
        expect(search.searchError.value).toBe('Search path denied');
    });

    it.each([
        'EVB_SERIALIZABLE_ERROR:{malformed',
        encodeSerializableErrorEnvelope({
            code: 'SEARCH_UNKNOWN',
            message: 'Untrusted search error',
        }),
    ])('falls back for malformed or unknown search envelopes', async (message) => {
        mockSearch.run.mockRejectedValue(new Error(message));
        const search = await createPdfSearch();

        const promise = search.search('alpha', '/tmp/work.pdf');
        await vi.advanceTimersByTimeAsync(0);

        await expect(promise).resolves.toBe(false);
        expect(search.searchError.value).toBe('errors.search.unavailable');
    });

    it('passes the current document revision and ignores stale progress and results', async () => {
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(requireDocumentRevisionToken('revision-a'));
        let requestId = '';
        let progressListener: (progress: {
            requestId: string;
            processed: number;
            total: number;
            results?: Array<{
                pageNumber: number;
                pageMatchIndex: number;
                matchIndex: number;
                startOffset: number;
                endOffset: number;
            }>;
        }) => void = () => {
            throw new Error('Progress listener was not registered');
        };
        let resolveSearch: (value: {
            results: Array<{
                pageNumber: number;
                pageMatchIndex: number;
                matchIndex: number;
                startOffset: number;
                endOffset: number;
            }>;
            truncated: boolean;
        }) => void = () => {};

        mockSearch.onProgress.mockImplementation((listener) => {
            progressListener = listener;
            return vi.fn();
        });
        mockSearch.run.mockImplementation(async (_pdfPath, _query, options) => {
            requestId = options.requestId;
            expect(options.documentRevision).toBe('revision-a');
            return new Promise((resolve) => {
                resolveSearch = resolve;
            });
        });
        const search = await createPdfSearch({ documentRevisionToken });

        const searchPromise = search.search('alpha', '/tmp/work.pdf', 1);
        await vi.advanceTimersByTimeAsync(0);

        documentRevisionToken.value = requireDocumentRevisionToken('revision-b');
        progressListener({
            requestId,
            processed: 1,
            total: 1,
            results: [
                {
                    pageNumber: 1,
                    pageMatchIndex: 0,
                    matchIndex: 0,
                    startOffset: 0,
                    endOffset: 5,
                },
            ],
        });
        resolveSearch({
            results: [
                {
                    pageNumber: 1,
                    pageMatchIndex: 0,
                    matchIndex: 0,
                    startOffset: 0,
                    endOffset: 5,
                },
            ],
            truncated: false,
        });

        await expect(searchPromise).resolves.toBe(false);
        expect(search.results.value).toEqual([]);
        expect(search.searchProgress.value).toBeUndefined();
        expect(search.isSearching.value).toBe(false);
    });

    it('resumes a search a rotation interrupts once the rotated revision is published', async () => {
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(requireDocumentRevisionToken('revision-a'));
        const matches = [0, 1].map((matchIndex) => ({
            pageNumber: matchIndex + 1,
            pageMatchIndex: 0,
            matchIndex,
            startOffset: 0,
            endOffset: 5,
        }));
        let progressListener: (progress: IPdfSearchTestProgress) => void = () => {
            throw new Error('Progress listener was not registered');
        };
        const interrupted = Promise.withResolvers<IPdfSearchRunResult>();
        mockSearch.onProgress.mockImplementation((listener) => {
            progressListener = listener;
            return vi.fn();
        });
        mockSearch.run.mockReturnValueOnce(interrupted.promise).mockResolvedValueOnce({
            results: matches,
            truncated: false,
        });
        const search = await createPdfSearch({ documentRevisionToken });
        void search.search('alpha', '/tmp/work.pdf', 2);
        await vi.advanceTimersByTimeAsync(0);
        progressListener({
            requestId: mockSearch.run.mock.calls[0]![2].requestId,
            processed: 2,
            total: 4,
            results: matches,
        });
        search.setResultIndex(1);

        // Page operations prepare every view, then publish the revision and reset search caches.
        search.adoptPageRotation(requireDocumentRevisionToken('revision-b'), [1], 90);
        await vi.advanceTimersByTimeAsync(0);
        expect(search.isSearching.value).toBe(true);
        expect(search.results.value[0]?.rotation).toBe(90);
        documentRevisionToken.value = requireDocumentRevisionToken('revision-b');
        search.resetSearchCache();
        await vi.advanceTimersByTimeAsync(0);
        search.resetSearchCache();
        interrupted.resolve({
            results: [],
            truncated: false,
        });
        await vi.advanceTimersByTimeAsync(0);

        expect(mockSearch.run.mock.calls.map(([, , options]) => options.documentRevision)).toEqual(['revision-a', 'revision-b']);
        expect(search.isSearching.value).toBe(false);
        expect(search.results.value.map((result) => result.matchIndex)).toEqual([0, 1]);
        expect(search.currentResult.value?.matchIndex).toBe(1);
    });

    it.each([
        {
            ending: 'failed',
            revisionWhenRunEnds: 'revision-a',
            outcome: () => Promise.reject(new Error('PDF source changed during text extraction')),
        },
        {
            ending: 'left behind',
            revisionWhenRunEnds: 'revision-b',
            outcome: () =>
                Promise.resolve<IPdfSearchRunResult>({
                    results: [],
                    truncated: false,
                }),
        },
    ])('reruns a search the rotation rewrite $ending once the rotated revision is published', async ({ revisionWhenRunEnds, outcome }) => {
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(requireDocumentRevisionToken('revision-a'));
        const runEnds = Promise.withResolvers<undefined>();
        mockSearch.run
            .mockImplementationOnce(async () => {
                await runEnds.promise;
                return outcome();
            })
            .mockResolvedValueOnce({
                results: [
                    {
                        pageNumber: 4,
                        pageMatchIndex: 0,
                        matchIndex: 0,
                        startOffset: 0,
                        endOffset: 5,
                    },
                ],
                truncated: false,
            });
        const search = await createPdfSearch({ documentRevisionToken });
        const searched = search.search('alpha', '/tmp/work.pdf', 4);
        await vi.advanceTimersByTimeAsync(0);
        // The main process can announce the new revision before the page operation returns.
        documentRevisionToken.value = requireDocumentRevisionToken(revisionWhenRunEnds);
        runEnds.resolve(undefined);
        await searched;
        expect(search.isSearching.value).toBe(false);
        expect(search.results.value).toEqual([]);

        search.adoptPageRotation(requireDocumentRevisionToken('revision-b'), [1], 90);
        expect(search.isSearching.value).toBe(true);
        documentRevisionToken.value = requireDocumentRevisionToken('revision-b');
        search.resetSearchCache();
        await vi.advanceTimersByTimeAsync(0);

        expect(mockSearch.run.mock.calls.map(([, , options]) => options.documentRevision)).toEqual(['revision-a', 'revision-b']);
        expect(search.searchError.value).toBeNull();
        expect(search.isSearching.value).toBe(false);
        expect(search.currentResult.value?.pageIndex).toBe(3);
    });

    it('resumes a result-window continuation the rotation rewrite canceled', async () => {
        const documentRevisionToken = ref<TDocumentRevisionToken | null>(requireDocumentRevisionToken('revision-a'));
        const match = (matchIndex: number) => ({
            pageNumber: matchIndex + 1,
            pageMatchIndex: 0,
            matchIndex,
            startOffset: 0,
            endOffset: 5,
        });
        const continuation = Promise.withResolvers<IPdfSearchRunResult>();
        mockSearch.run
            .mockResolvedValueOnce({
                results: [match(0)],
                truncated: true,
            })
            .mockReturnValueOnce(continuation.promise)
            .mockResolvedValueOnce({
                results: [match(1)],
                truncated: false,
            });
        const search = await createPdfSearch({ documentRevisionToken });
        await expect(search.search('alpha', '/tmp/work.pdf', 2)).resolves.toBe(true);
        const nextWindow = search.goToResult('next');
        continuation.resolve({
            results: [],
            truncated: false,
            canceled: true,
        });
        await nextWindow;
        expect(search.results.value).toEqual([]);

        search.adoptPageRotation(requireDocumentRevisionToken('revision-b'), [1], 90);
        documentRevisionToken.value = requireDocumentRevisionToken('revision-b');
        search.resetSearchCache();
        await vi.advanceTimersByTimeAsync(0);

        expect(mockSearch.run.mock.calls.map(([, , options]) => [options.documentRevision, options.resultOffset])).toEqual([
            ['revision-a', undefined],
            ['revision-a', 1],
            ['revision-b', 1],
        ]);
        expect(search.isSearching.value).toBe(false);
        expect(search.currentResult.value?.matchIndex).toBe(1);
    });

    it('drops a scheduled search before it reaches the backend when the search tab is left', async () => {
        const search = await createPdfSearch();

        const promise = search.search('alpha', '/tmp/work.pdf', 928);
        search.cancelSearch();

        await vi.advanceTimersByTimeAsync(0);
        await expect(promise).resolves.toBe(false);
        expect(mockSearch.run).not.toHaveBeenCalled();
        expect(search.isSearching.value).toBe(false);
        expect(search.searchQuery.value).toBe('alpha');
    });

    it('cancels the in-flight backend request and ignores everything it reports afterwards', async () => {
        let requestId = '';
        let progressListener: (progress: IPdfSearchTestProgress) => void = () => {
            throw new Error('Progress listener was not registered');
        };
        let resolveSearch: (value: IPdfSearchRunResult) => void = () => {};
        const unsubscribeProgress = vi.fn();
        const match = {
            pageNumber: 3,
            pageMatchIndex: 0,
            matchIndex: 0,
            startOffset: 8,
            endOffset: 12,
        };

        mockSearch.onProgress.mockImplementation((listener) => {
            progressListener = listener;
            return unsubscribeProgress;
        });
        mockSearch.run.mockImplementation(async (_pdfPath, _query, options) => {
            requestId = options.requestId;
            return new Promise((resolve) => {
                resolveSearch = resolve;
            });
        });
        const search = await createPdfSearch();

        const promise = search.search('alpha', '/tmp/work.pdf', 928);
        await vi.advanceTimersByTimeAsync(0);
        expect(search.isSearching.value).toBe(true);

        search.cancelSearch();

        expect(mockSearch.cancel).toHaveBeenCalledWith(requestId);
        expect(unsubscribeProgress).toHaveBeenCalledTimes(1);
        expect(search.isSearching.value).toBe(false);

        progressListener({
            requestId,
            processed: 400,
            total: 928,
            results: [match],
            truncated: true,
        });

        expect(search.results.value).toEqual([]);
        expect(search.searchProgress.value).toBeUndefined();
        expect(search.isTruncated.value).toBe(false);

        resolveSearch({
            results: [match],
            truncated: true,
        });
        await expect(promise).resolves.toBe(false);

        expect(search.results.value).toEqual([]);
        expect(search.isTruncated.value).toBe(false);
        expect(search.isSearching.value).toBe(false);
        expect(search.submittedSearchQuery.value).toBe('alpha');
    });

    it('uses shallowRef for results and pageMatches, skips empty/unchanged deltas, and retains unchanged page entries by reference', async () => {
        let requestId = '';
        let progressListener: (progress: IPdfSearchTestProgress) => void = () => {
            throw new Error('Progress listener was not registered');
        };
        let resolveSearch: (value: IPdfSearchRunResult) => void = () => {};
        const hitPage1: IPdfSearchBackendMatch = {
            pageNumber: 1,
            pageMatchIndex: 0,
            matchIndex: 0,
            startOffset: 4,
            endOffset: 9,
            excerpt: { before: 'a ', match: 'alpha', after: ' b' },
        };
        const hitPage2: IPdfSearchBackendMatch = {
            pageNumber: 2,
            pageMatchIndex: 0,
            matchIndex: 1,
            startOffset: 10,
            endOffset: 15,
            excerpt: { before: 'c ', match: 'alpha', after: ' d' },
        };
        const hitPage3: IPdfSearchBackendMatch = {
            pageNumber: 3,
            pageMatchIndex: 0,
            matchIndex: 2,
            startOffset: 20,
            endOffset: 25,
            excerpt: { before: 'e ', match: 'alpha', after: ' f' },
        };
        const hitPage4Replacement: IPdfSearchBackendMatch = {
            pageNumber: 4,
            pageMatchIndex: 0,
            matchIndex: 1,
            startOffset: 30,
            endOffset: 35,
            excerpt: { before: 'g ', match: 'alpha', after: ' h' },
        };

        mockSearch.onProgress.mockImplementation((listener) => {
            progressListener = listener;
            return vi.fn();
        });
        mockSearch.run.mockImplementation(async (_pdfPath, _query, options) => {
            requestId = options.requestId;
            return new Promise((resolve) => {
                resolveSearch = resolve;
            });
        });
        const search = await createPdfSearch();

        const promise = search.search('alpha', '/tmp/work.pdf', 500);
        await vi.advanceTimersByTimeAsync(0);

        // Initial streamed batch on page 1.
        progressListener({
            requestId,
            processed: 1,
            total: 500,
            results: [hitPage1],
            resultsStartIndex: 0,
            truncated: false,
        });
        const resultsAfterBatch1 = search.results.value;
        const pageMatchesAfterBatch1 = search.pageMatches.value;
        const page0Entry = search.getMatchesForPage(requirePageIndex(0));
        expect(page0Entry).not.toBeNull();
        expect(isReactive(resultsAfterBatch1[0])).toBe(false);
        expect(isReactive(pageMatchesAfterBatch1)).toBe(false);

        // Progress-only update without results must NOT touch results/pageMatches references.
        progressListener({
            requestId,
            processed: 50,
            total: 500,
        });
        expect(search.searchProgress.value?.processed).toBe(50);
        expect(search.results.value).toBe(resultsAfterBatch1);
        expect(search.pageMatches.value).toBe(pageMatchesAfterBatch1);

        // Empty append delta must NOT rebuild results or pageMatches.
        progressListener({
            requestId,
            processed: 100,
            total: 500,
            results: [],
            resultsStartIndex: 1,
            truncated: false,
        });
        expect(search.searchProgress.value?.processed).toBe(100);
        expect(search.results.value).toBe(resultsAfterBatch1);
        expect(search.pageMatches.value).toBe(pageMatchesAfterBatch1);

        // Unchanged provisional window resend (startIndex 0) must NOT rebuild, but still updates truncated flag.
        progressListener({
            requestId,
            processed: 120,
            total: 500,
            results: [{ ...hitPage1, excerpt: { ...hitPage1.excerpt! } }],
            resultsStartIndex: 0,
            truncated: true,
        });
        expect(search.results.value).toBe(resultsAfterBatch1);
        expect(search.pageMatches.value).toBe(pageMatchesAfterBatch1);
        expect(search.isTruncated.value).toBe(true);

        // Pure append delta on page 2 replaces top-level refs cleanly while retaining page 0 entry by reference.
        progressListener({
            requestId,
            processed: 150,
            total: 500,
            results: [hitPage2, hitPage3],
            resultsStartIndex: 1,
            truncated: false,
        });
        expect(search.results.value).not.toBe(resultsAfterBatch1);
        expect(search.pageMatches.value).not.toBe(pageMatchesAfterBatch1);
        expect(search.results.value).toHaveLength(3);
        expect(search.getMatchesForPage(requirePageIndex(0))).toBe(page0Entry);
        expect(search.getMatchesForPage(requirePageIndex(1))).not.toBeNull();
        expect(search.getMatchesForPage(requirePageIndex(2))).not.toBeNull();

        // Suffix replacement starting at index 1 drops pages 1 & 2, adds page 3, and retains page 0 by reference.
        progressListener({
            requestId,
            processed: 200,
            total: 500,
            results: [hitPage4Replacement],
            resultsStartIndex: 1,
            truncated: false,
        });
        expect(search.results.value).toHaveLength(2);
        expect(search.getMatchesForPage(requirePageIndex(0))).toBe(page0Entry);
        expect(search.getMatchesForPage(requirePageIndex(1))).toBeNull();
        expect(search.getMatchesForPage(requirePageIndex(2))).toBeNull();
        const page3Entry = search.getMatchesForPage(requirePageIndex(3));
        expect(page3Entry).not.toBeNull();

        // Final response with identical matches retains both page 0 and page 3 entries by reference.
        resolveSearch({
            results: [hitPage1, hitPage4Replacement],
            truncated: false,
        });
        await promise;
        expect(search.getMatchesForPage(requirePageIndex(0))).toBe(page0Entry);
        expect(search.getMatchesForPage(requirePageIndex(3))).toBe(page3Entry);
    });
});
