import { afterEach, describe, expect, it, vi } from 'vitest';
import { createReleaseCatalogLoader, fetchReleaseDataWithRetry, getMissingConfiguredReleaseTags } from '@releaseSelection';

describe('latest landing release retry', () => {
    afterEach(() => {
        vi.useRealTimers();
    });

    it('identifies configured rollback tags omitted from the catalog page', () => {
        expect(getMissingConfiguredReleaseTags([{ tag_name: 'v100' }, { tag_name: 'v99' }], ['v100', 'v20', 'v20'])).toEqual(['v20']);
    });

    it('fits a full retry after a 3.2 s attempt timeout within the 7 s default budget', async () => {
        vi.useFakeTimers();
        let attempts = 0;

        const resultPromise = fetchReleaseDataWithRetry({
            fetchResult: (signal) =>
                new Promise<string[]>((onFulfilled, onRejected) => {
                    attempts += 1;
                    const currentAttempt = attempts;
                    const onAbort = () => onRejected(new Error('aborted by total deadline'));
                    signal.addEventListener('abort', onAbort, { once: true });
                    const timer = setTimeout(
                        () => {
                            signal.removeEventListener('abort', onAbort);
                            if (currentAttempt === 1) {
                                onRejected(new Error('upstream attempt timed out'));
                            } else {
                                onFulfilled(['v2.0.0']);
                            }
                        },
                        currentAttempt === 1 ? 3_200 : 3_100,
                    );
                    signal.addEventListener('abort', () => clearTimeout(timer), { once: true });
                }),
            random: () => 1,
        });

        await vi.advanceTimersByTimeAsync(3_200 + 563 + 3_100);
        await expect(resultPromise).resolves.toEqual(['v2.0.0']);
        expect(attempts).toBe(2);
    });

    it('enforces the 7 s default total deadline when upstream hangs', async () => {
        vi.useFakeTimers();

        const pending = fetchReleaseDataWithRetry({
            fetchResult: () => new Promise<string[]>(() => undefined),
        });
        const rejection = expect(pending).rejects.toMatchObject({ name: 'TimeoutError' });

        await vi.advanceTimersByTimeAsync(7_000);
        await rejection;
    });
});

describe('release catalog cache', () => {
    it('does not replace last-known-good data with an unusable empty catalog', async () => {
        let now = 0;
        const loader = createReleaseCatalogLoader<string[]>({
            freshForMs: 10,
            staleForMs: 100,
            now: () => now,
        });
        await loader({
            cacheKey: 'catalog',
            fetchCatalog: async () => ['v2'],
            isUsableCatalog: (catalog) => catalog.length > 0,
        });
        now = 11;

        await expect(
            loader({
                cacheKey: 'catalog',
                fetchCatalog: async () => [],
                isUsableCatalog: (catalog) => catalog.length > 0,
            }),
        ).resolves.toEqual({
            catalog: ['v2'],
            stale: true,
        });
    });
});
