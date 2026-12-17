import { mkdtemp, rm } from 'node:fs/promises';
import { EventEmitter } from 'node:events';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { toSearchIpcError } from '@electron/features/search/main/searchErrors';
import { describe, expect, it, vi } from 'vitest';
import { requireRequestId } from '@contracts/shared';
import { buildSearchIndex } from '@electron/features/search/searchIndex';
import { runWithMainOperationCancellationSignal } from '@electron/operation-lifecycle/mainOperationLifecycle';
describe('native search error mapping', () => {
    it.each([
        ['invalid-request', 'SEARCH_INVALID_PAYLOAD', false],
        ['too-large', 'SEARCH_WORKER_LIMIT', false],
        ['corrupt-xref', 'SEARCH_WORKER_ERROR', false],
        ['unsupported-filter', 'SEARCH_WORKER_ERROR', false],
        ['io', 'SEARCH_WORKER_ERROR', true],
        ['native-failure', 'SEARCH_WORKER_ERROR', true],
    ] as const)('maps %s exclusively by code', (nativeCode, searchCode, retryable) => {
        const error = Object.assign(new Error('translated detail'), { code: nativeCode });
        expect(toSearchIpcError(error).errorEnvelope).toMatchObject({
            code: searchCode,
            retryable,
        });
    });
});

describe('search service coverage', () => {
    it.each([false, true])('retains capped coverage (warmup: %s)', async (warmup) => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-index-coverage-'));
        const coverage = {
            pageCount: 3,
            pagesScanned: 2,
            pagesWritten: 1,
            truncated: true,
            missingTextPageSample: [2],
        };
        const sender = Object.assign(new EventEmitter(), {
            id: 71,
            send: vi.fn(),
            isDestroyed: () => false,
        });
        const { createSearchService } = await import('@electron/features/search/main/searchService');
        const service = createSearchService();
        try {
            service.subscribeProgress({ sender: sender as never });
            const response = await service.run(
                { sender: sender as never },
                {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                    requestIdPrefix: 'coverage',
                    query: 'last-page-only',
                    warmup,
                    pageCount: 3,
                    resolveDocument: async () => ({
                        indexPath: join(directory, 'index'),
                        documentRevision: 'revision',
                        async *readPages() {
                            yield { pageNumber: 1, text: 'first' };
                            yield { pageNumber: 2, text: '' };
                            yield { pageNumber: 3, text: '', overBudget: true as const };
                        },
                    }),
                },
            );
            expect(response).toEqual({
                results: [],
                truncated: false,
                coverage: coverage,
            });
            const events = vi.mocked(sender.send).mock.calls.map((call) => call[1]);
            expect(events).toContainEqual(
                expect.objectContaining({
                    processed: 2,
                    total: 3,
                    status: 'success',
                    coverage: coverage,
                }),
            );
        } finally {
            await service.shutdown();
            await rm(directory, { recursive: true, force: true });
        }
    });

    // A reloaded page starts with no search state, so its old requests have no reader.
    it.each(['did-start-navigation', 'render-process-gone', 'destroyed'])(
        'stops the searches of a page that goes away (%s)',
        async (end) => {
            const sender = Object.assign(new EventEmitter(), {
                id: 73,
                send: vi.fn(),
                isDestroyed: () => false,
            });
            const started = Promise.withResolvers<AbortSignal>();
            const { createSearchService } = await import('@electron/features/search/main/searchService');
            const service = createSearchService();
            try {
                const search = service.run(
                    { sender: sender as never },
                    {
                        matchCase: false,
                        wholeWord: false,
                        useRegex: false,
                        requestId: requireRequestId('reloaded-page'),
                        requestIdPrefix: 'search',
                        query: 'needle',
                        resolveDocument: (signal) =>
                            new Promise((_resolve, reject) => {
                                started.resolve(signal);
                                signal.addEventListener('abort', () => reject(new Error('Search canceled')), { once: true });
                            }),
                    },
                );
                const signal = await started.promise;

                sender.emit(end, {}, 'app://renderer/', false, true);

                expect(signal.aborted).toBe(true);
                await expect(search).resolves.toMatchObject({ canceled: true });
            } finally {
                await service.shutdown();
            }
        },
    );
});

/** Pages that are extracted only as the test opens them. */
function gatedPages(texts: readonly string[]) {
    const gates = texts.map(() => Promise.withResolvers<undefined>());
    return {
        open: (...pageNumbers: number[]) => pageNumbers.forEach((pageNumber) => gates[pageNumber - 1]!.resolve(undefined)),
        openAll: () => gates.forEach((gate) => gate.resolve(undefined)),
        async *readPages(signal: AbortSignal) {
            for (const [index, text] of texts.entries()) {
                await Promise.race([
                    gates[index]!.promise,
                    new Promise((_resolve, reject) => {
                        if (signal.aborted) {
                            reject(signal.reason);
                        }
                        signal.addEventListener('abort', () => reject(signal.reason), { once: true });
                    }),
                ]);
                yield {
                    pageNumber: index + 1,
                    text,
                };
            }
        },
    };
}

async function withIndexDirectory(run: (indexPath: string, onCleanup: (cleanup: () => Promise<unknown>) => void) => Promise<void>) {
    const directory = await mkdtemp(join(tmpdir(), 'evb-search-build-'));
    const cleanups: Array<() => Promise<unknown>> = [];
    try {
        await run(join(directory, 'index'), (cleanup) => cleanups.push(cleanup));
    } finally {
        for (const cleanup of cleanups.reverse()) {
            await cleanup();
        }
        await rm(directory, {
            recursive: true,
            force: true,
        });
    }
}

describe('shared index builds', () => {
    it('keeps a build running for the searches that joined it after the request that started it ends', () =>
        withIndexDirectory(async (indexPath) => {
            const source = gatedPages(['first page']);
            const document = {
                indexPath,
                documentRevision: 'revision',
                readPages: vi.fn(source.readPages),
            };
            const request = new AbortController();
            const first = runWithMainOperationCancellationSignal(request.signal, () => buildSearchIndex(document));
            const joined = buildSearchIndex(document);
            request.abort(new Error('IPC invoke canceled'));
            source.open(1);

            await expect(joined).resolves.toMatchObject({ pagesWritten: 1 });
            await expect(first).resolves.toMatchObject({ pagesWritten: 1 });
            expect(document.readPages).toHaveBeenCalledOnce();
        }));
});

describe('provisional search matches', () => {
    const coverage = {
        pageCount: 3,
        pagesScanned: 3,
        pagesWritten: 3,
        truncated: false,
        missingTextPageSample: [],
    };

    async function searchWhileIndexing(
        indexPath: string,
        options: {
            pages?: readonly string[];
            query?: string;
            resultOffset?: number;
            useRegex?: boolean;
            limit?: number;
            onCleanup?: (cleanup: () => Promise<unknown>) => void;
            beforeSearch?: (
                document: {
                    indexPath: string;
                    documentRevision: string;
                    readPages: (signal: AbortSignal) => AsyncGenerator<{
                        pageNumber: number;
                        text: string;
                    }>;
                },
                source: ReturnType<typeof gatedPages>,
            ) => Promise<void>;
        } = {},
    ) {
        const indexer = Promise.withResolvers<undefined>();
        const source = gatedPages(options.pages ?? ['a needle here', 'nothing', 'Needle needle']);
        const document = {
            indexPath,
            documentRevision: 'revision',
            async *readPages(signal: AbortSignal) {
                yield* source.readPages(signal);
                await indexer.promise;
            },
        };
        const sender = Object.assign(new EventEmitter(), {
            id: 74,
            send: vi.fn(),
            isDestroyed: () => false,
        });
        const { createSearchService } = await import('@electron/features/search/main/searchService');
        const service = createSearchService();
        const progress = () =>
            vi
                .mocked(sender.send)
                .mock.calls.map(
                    (call) =>
                        call[1] as {
                            requestId: string;
                            processed: number;
                            status?: string;
                            results?: Array<Record<string, unknown>>;
                            truncated?: boolean;
                        },
                )
                .filter((event) => event.requestId === 'provisional');
        const provisional = () => progress().filter((event) => event.results !== undefined);
        let search: Promise<unknown> | null = null;
        let finalized = false;
        const finalize = async () => {
            if (finalized) {
                return;
            }
            finalized = true;
            source.openAll();
            indexer.resolve(undefined);
            await search?.catch(() => undefined);
            await service.shutdown();
        };
        options.onCleanup?.(finalize);
        try {
            await options.beforeSearch?.(document, source);
            service.subscribeProgress({ sender: sender as never });
            search = service.run(
                { sender: sender as never },
                {
                    matchCase: false,
                    wholeWord: false,
                    useRegex: options.useRegex ?? false,
                    ...(options.limit === undefined ? {} : { limit: options.limit }),
                    ...(options.resultOffset === undefined ? {} : { resultOffset: options.resultOffset }),
                    requestId: requireRequestId('provisional'),
                    requestIdPrefix: 'search',
                    query: options.query ?? 'needle',
                    pageCount: 3,
                    resolveDocument: async () => document,
                },
            );
            const response = search.finally(() => service.shutdown());
            response.catch(() => undefined);
            return {
                source,
                progress,
                provisional,
                replayProgress: () => service.subscribeProgress({ sender: sender as never }),
                // The index is written once the test has seen what it shows before.
                releaseIndexer: () => indexer.resolve(undefined),
                response,
            };
        } catch (error) {
            await finalize();
            throw error;
        }
    }

    const match = (pageNumber: number, pageMatchIndex: number, matchIndex: number, startOffset: number, before: string, after: string) => ({
        pageNumber,
        pageMatchIndex,
        matchIndex,
        startOffset,
        endOffset: startOffset + 6,
        excerpt: expect.objectContaining({
            before,
            match: startOffset === 0 && pageNumber === 3 ? 'Needle' : 'needle',
            after,
        }),
    });

    it('shows the matches of extracted pages before the index exists, then the indexed answer', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const { source, provisional, releaseIndexer, response } = await searchWhileIndexing(indexPath, { onCleanup });
            source.open(1);
            await vi.waitFor(() =>
                expect(provisional().at(-1)).toMatchObject({
                    results: [match(1, 0, 0, 2, 'a ', ' here')],
                    truncated: false,
                }),
            );
            source.open(2, 3);
            await vi.waitFor(() => expect(provisional().at(-1)?.results).toHaveLength(3));
            releaseIndexer();

            await expect(response).resolves.toEqual({
                results: [match(1, 0, 0, 2, 'a ', ' here'), match(3, 0, 1, 0, '', ' needle'), match(3, 1, 2, 7, 'Needle ', '')],
                truncated: false,
                coverage,
            });
            expect(provisional().at(-1)).toMatchObject({
                results: [match(1, 0, 0, 2, 'a ', ' here'), match(3, 0, 1, 0, '', ' needle'), match(3, 1, 2, 7, 'Needle ', '')],
                resultsStartIndex: 0,
                truncated: false,
            });
        }));

    it('streams a leading-space literal query across a long blank layout run', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const blank = ' '.repeat(32 * 1024);
            const { source, provisional, releaseIndexer, response } = await searchWhileIndexing(indexPath, {
                pages: [`${blank}x needle`],
                query: ' needle',
                onCleanup,
            });
            source.open(1);
            await vi.waitFor(() =>
                expect(provisional().at(-1)).toMatchObject({
                    processed: 1,
                    status: 'running',
                    results: [
                        expect.objectContaining({
                            pageNumber: 1,
                            matchIndex: 0,
                            startOffset: blank.length + 1,
                            endOffset: blank.length + 8,
                            excerpt: expect.objectContaining({ match: ' needle' }),
                        }),
                    ],
                    truncated: false,
                }),
            );
            releaseIndexer();

            await expect(response).resolves.toMatchObject({ results: [expect.objectContaining({ pageNumber: 1, matchIndex: 0 })] });
        }));

    it('omits unchanged provisional result arrays on subsequent progress-only page ticks while replaying the full window', () =>
        withIndexDirectory(async (indexPath, onCleanup) => {
            const { source, progress, provisional, replayProgress, releaseIndexer, response } = await searchWhileIndexing(indexPath, {
                pages: ['a needle here', 'nothing on page two', 'still nothing on page three'],
                onCleanup,
            });
            source.open(1);
            await vi.waitFor(() => expect(provisional()).toHaveLength(1));
            const initialProvisionalCount = provisional().length;

            source.open(2);
            await vi.waitFor(() => expect(progress().some((event) => event.processed >= 2 && event.status === 'running')).toBe(true));
            source.open(3);
            await vi.waitFor(() => expect(progress().some((event) => event.processed >= 3 && event.status === 'running')).toBe(true));

            // Subsequent progress-only ticks advance `processed` without resending the unchanged provisional results window.
            expect(provisional()).toHaveLength(initialProvisionalCount);
            const page3Progress = progress().find((event) => event.processed === 3 && event.status === 'running');
            expect(page3Progress).toBeDefined();
            expect(page3Progress?.results).toBeUndefined();

            // Replaying progress to a subscribing owner delivers the full retained provisional window intact.
            replayProgress();
            expect(provisional()).toHaveLength(initialProvisionalCount + 1);
            expect(provisional().at(-1)).toMatchObject({
                processed: 3,
                status: 'running',
                results: [expect.objectContaining({ pageNumber: 1, matchIndex: 0 })],
                truncated: false,
            });

            releaseIndexer();
            await expect(response).resolves.toMatchObject({ results: [expect.objectContaining({ pageNumber: 1, matchIndex: 0 })] });
        }));
});
