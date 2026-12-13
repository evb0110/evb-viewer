import { createApkChecksumLoader } from '@landing/server/utils/apkChecksums';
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

describe('Android release checksums', () => {
    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('coalesces requests per release, keeping only exact APK checksum entries', async () => {
        const load = createApkChecksumLoader();
        const digest = 'a'.repeat(64);
        const fetchMock = vi.fn(
            async () =>
                new Response([digest + '  test.apk', digest + '  test.exe', digest + '  test.apk.sig', 'short  other.apk'].join('\r\n')),
        );
        vi.stubGlobal('fetch', fetchMock);
        const url = 'https://example.test/v1/SHA256SUMS';
        const expected = new Map([['test.apk', digest]]);
        await expect(Promise.all([load('v1', url), load('v1', url)])).resolves.toEqual([expected, expected]);
        await expect(load('v1', url)).resolves.toEqual(expected);
        expect(fetchMock).toHaveBeenCalledTimes(1);
        await load('v2', 'https://example.test/v2/SHA256SUMS');
        expect(fetchMock).toHaveBeenCalledTimes(2);
    });

    it('omits the checksum on timeout and retries after the temporary miss expires', async () => {
        vi.useFakeTimers();
        const load = createApkChecksumLoader();
        const fetchMock = vi
            .fn()
            .mockRejectedValueOnce(new DOMException('deadline', 'TimeoutError'))
            .mockResolvedValueOnce(new Response('c'.repeat(64) + '  app.apk'));
        vi.stubGlobal('fetch', fetchMock);
        const url = 'https://example.test/v1/SHA256SUMS';
        expect((await load('v1', url)).size).toBe(0);
        expect((await load('v1', url)).size).toBe(0);
        expect(fetchMock).toHaveBeenCalledTimes(1);
        await vi.advanceTimersByTimeAsync(301_000);
        expect((await load('v1', url)).get('app.apk')).toBe('c'.repeat(64));
    });
});
