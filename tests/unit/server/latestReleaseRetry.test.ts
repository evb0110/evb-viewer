import {describe, expect, it} from 'vitest';
import {createReleaseCatalogLoader, getMissingConfiguredReleaseTags} from '@releaseSelection';

describe('latest landing release retry', () => {
    it('identifies configured rollback tags omitted from the catalog page', () => {
        expect(getMissingConfiguredReleaseTags([{tag_name: 'v100'}, {tag_name: 'v99'}], ['v100', 'v20', 'v20'])).toEqual(['v20']);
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
