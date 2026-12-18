import { EventEmitter } from 'node:events';
import { toSearchIpcError } from '@electron/features/search/main/searchErrors';
import { describe, expect, it, vi } from 'vitest';
import { requireRequestId } from '@contracts/shared';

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

describe('search service lifecycle', () => {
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
