import { effectScope, isReactive, ref } from 'vue';
import { describe, expect, it, vi } from 'vitest';
import { DOCUMENT_SOURCE_SEARCH_MIN_QUERY_LENGTH } from '@contracts/search';
import { useDocumentSearchSession } from '@app/modules/workspace-shell/composables/useDocumentSearchSession';
import type {
    IDocumentSearchBackend,
    IDocumentSearchRequest,
    IDocumentSearchResponse,
} from '@app/modules/document-viewer/search/documentSearch';

function createDeferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((nextResolve) => {
        resolve = nextResolve;
    });
    return {
        promise,
        resolve,
    };
}

function createMatch(pageIndex: number, matchIndex: number) {
    return {
        pageIndex,
        pageMatchIndex: matchIndex,
        matchIndex,
        startOffset: matchIndex,
        endOffset: matchIndex + 1,
    };
}

function withSession<T>(factory: () => T) {
    const scope = effectScope();
    const session = scope.run(factory);
    if (!session) {
        throw new Error('Document search test session failed to initialize');
    }
    return {
        session,
        stop: () => scope.stop(),
    };
}

describe('useDocumentSearchSession', () => {
    it('preserves quoted inner spaces through the document search backend', async () => {
        const harness = withSession(() =>
            useDocumentSearchSession({
                backend: {
                    minQueryLength: 2,
                    search: async (request) => ({
                        results: [
                            {
                                ...createMatch(0, 0),
                                startOffset: 6,
                                endOffset: 13,
                                excerpt: {
                                    prefix: false,
                                    suffix: false,
                                    before: 'before',
                                    match: request.query,
                                    after: 'after',
                                },
                            },
                        ],
                        truncated: false,
                    }),
                },
            }),
        );
        harness.session.setQuery('  " hello "  ');
        expect(await harness.session.run()).toBe(true);
        expect(harness.session.submittedQuery.value).toBe(' hello ');
        expect(harness.session.results.value).toMatchObject([
            {
                startOffset: 6,
                endOffset: 13,
                excerpt: { match: ' hello ' },
            },
        ]);
        expect(isReactive(harness.session.results.value[0])).toBe(false);
        harness.stop();
    });

    it('continues within a page and reverse-wraps without retaining preceding windows', async () => {
        let pending: ReturnType<typeof createDeferred<IDocumentSearchResponse>> | null = null;
        const harness = withSession(() =>
            useDocumentSearchSession({
                backend: {
                    minQueryLength: 2,
                    search: async (request) => {
                        if (pending) {
                            return pending.promise;
                        }
                        const allResults = Array.from({ length: 561 }, (_, index) => ({
                            ...createMatch(index === 560 ? 1 : 0, index),
                            pageMatchIndex: index === 560 ? 0 : index,
                        }));
                        const offset = request.resultOffset === 'last' ? 61 : (request.resultOffset ?? 0);
                        return {
                            results: allResults.slice(offset, offset + 500),
                            truncated: request.resultOffset !== 'last' && offset + 500 < allResults.length,
                        };
                    },
                },
            }),
        );
        const session = harness.session;
        session.setQuery('valve');
        await session.run();
        session.select(499);
        session.setQuery('unsubmitted draft');
        pending = createDeferred<IDocumentSearchResponse>();
        session.navigate('next');
        session.cancel();
        pending.resolve({
            results: [],
            truncated: false,
        });
        await Promise.resolve();
        pending = null;
        expect(session.results.value).toHaveLength(500);
        expect(session.isTruncated.value).toBe(true);
        expect(session.navigate('next')).toBe(true);
        await vi.waitFor(() => expect(session.isSearching.value).toBe(false));
        expect(session.results.value).toHaveLength(61);
        expect(session.results.value[session.currentResultIndex.value]).toMatchObject({
            matchIndex: 500,
            pageMatchIndex: 500,
        });
        session.navigate('previous');
        await vi.waitFor(() => expect(session.isSearching.value).toBe(false));
        expect(session.results.value[session.currentResultIndex.value]?.matchIndex).toBe(499);
        session.select(0);
        session.navigate('previous');
        await vi.waitFor(() => expect(session.isSearching.value).toBe(false));
        expect(session.results.value).toHaveLength(500);
        expect(session.results.value[session.currentResultIndex.value]).toMatchObject({
            matchIndex: 560,
            pageIndex: 1,
        });
        session.select(0);
        session.navigate('previous');
        await vi.waitFor(() => expect(session.isSearching.value).toBe(false));
        expect(session.results.value[session.currentResultIndex.value]?.matchIndex).toBe(60);
        harness.stop();
    });

    it('aborts an older run and rejects its late result', async () => {
        const requests: IDocumentSearchRequest[] = [];
        const responses: Array<ReturnType<typeof createDeferred<IDocumentSearchResponse>>> = [];
        const backend: IDocumentSearchBackend = {
            minQueryLength: 1,
            search: vi.fn((request) => {
                requests.push(request);
                const response = createDeferred<IDocumentSearchResponse>();
                responses.push(response);
                return response.promise;
            }),
        };
        const harness = withSession(() => useDocumentSearchSession({ backend }));

        harness.session.setQuery('first');
        const firstRun = harness.session.run();
        harness.session.setQuery('second');
        const secondRun = harness.session.run();

        expect(requests[0]?.signal.aborted).toBe(true);
        responses[0]?.resolve({
            results: [createMatch(0, 0)],
            truncated: false,
        });
        await expect(firstRun).resolves.toBe(false);
        expect(harness.session.results.value).toEqual([]);

        responses[1]?.resolve({
            results: [createMatch(4, 0)],
            truncated: false,
        });
        await expect(secondRun).resolves.toBe(true);
        expect(harness.session.results.value[0]?.pageIndex).toBe(4);
        harness.stop();
    });

    it('clears state and fences results when the document revision changes', async () => {
        const staleResponse = createDeferred<IDocumentSearchResponse>();
        const staleRequest = { current: null as IDocumentSearchRequest | null };
        const backend: IDocumentSearchBackend = {
            minQueryLength: 1,
            search: (request) => {
                staleRequest.current = request;
                return staleResponse.promise;
            },
        };
        const documentRevision = ref<string | null>('revision-1');
        const harness = withSession(() =>
            useDocumentSearchSession({
                backend,
                documentRevision,
            }),
        );

        harness.session.setQuery('document');
        const run = harness.session.run();
        documentRevision.value = 'revision-2';

        expect(staleRequest.current?.signal.aborted).toBe(true);
        expect(harness.session.query.value).toBe('');
        expect(harness.session.results.value).toEqual([]);
        staleResponse.resolve({
            results: [createMatch(8, 0)],
            truncated: false,
        });

        await expect(run).resolves.toBe(false);
        expect(harness.session.results.value).toEqual([]);
        harness.stop();
    });

    it('reports the document-source contract minimum while no backend is attached', async () => {
        const backend = ref<IDocumentSearchBackend | null>(null);
        const harness = withSession(() => useDocumentSearchSession({ backend }));

        expect(harness.session.minQueryLength.value).toBe(DOCUMENT_SOURCE_SEARCH_MIN_QUERY_LENGTH);

        harness.session.setQuery('a');
        await expect(harness.session.run()).resolves.toBe(false);

        const search = vi.fn(async () => ({
            results: [createMatch(0, 0)],
            truncated: false,
        }));
        backend.value = {
            minQueryLength: 4,
            search,
        };

        expect(harness.session.minQueryLength.value).toBe(4);

        harness.session.setQuery('abc');
        await expect(harness.session.run()).resolves.toBe(false);
        expect(search).not.toHaveBeenCalled();

        harness.session.setQuery('abcd');
        await expect(harness.session.run()).resolves.toBe(true);
        expect(search).toHaveBeenCalledTimes(1);
        harness.stop();
    });
});
