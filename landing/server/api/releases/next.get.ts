import { createReleaseCatalogLoader, fetchReleaseDataWithRetry, getReleaseFetchStatusCode, parseReleaseTagList } from '@releaseSelection';
import { selectNextRelease, type INextReleaseResponse } from '../../../shared/nextRelease';

const CATALOG_PAGE_SIZE = 100;
const GITHUB_RELEASE_FETCH_TIMEOUT_MS = 3_200;
const loadNextCatalog = createReleaseCatalogLoader<unknown[]>();

function parseHttpsUrl(value: string): string | null {
    try {
        const url = new URL(value);
        return url.protocol === 'https:' ? url.href.replace(/\/+$/u, '') : null;
    } catch {
        return null;
    }
}

/** EVB Viewer Next discovery. Independent of the Electron `latest` route: neither returns the other's releases. */
export default defineEventHandler(async (event): Promise<INextReleaseResponse> => {
    const config = useRuntimeConfig(event);
    setHeader(event, 'cache-control', 'private, no-store, max-age=0');
    const unavailable = () => createError({ statusCode: 503, statusMessage: 'No EVB Viewer Next release is currently available' });

    const githubApiBase = parseHttpsUrl(String(config.githubApiBase || 'https://api.github.com'));
    if (!githubApiBase) {
        throw createError({ statusCode: 500, statusMessage: 'GitHub API base URL must use HTTPS' });
    }
    const githubOwner = String(config.githubOwner || 'evb0110');
    const githubRepo = String(config.githubRepo || 'evb-viewer');
    const githubToken = String(config.githubToken || '');
    const withdrawnTags = new Set(parseReleaseTagList(String(config.releaseWithdrawnTags || '')));
    const headers: Record<string, string> = {
        accept: 'application/vnd.github+json',
        'x-github-api-version': '2022-11-28',
    };
    if (githubToken && new URL(githubApiBase).hostname.toLowerCase() === 'api.github.com') {
        headers.authorization = `Bearer ${githubToken}`;
    }
    const releasesUrl = `${githubApiBase}/repos/${encodeURIComponent(githubOwner)}/${encodeURIComponent(githubRepo)}/releases`;

    async function fetchCatalog(signal: AbortSignal): Promise<unknown[]> {
        // ofetch ignores `timeout` when `signal` is supplied, so compose the deadline into `signal`.
        const page = async (number: number) => {
            const releases = await $fetch<unknown>(releasesUrl, {
                headers,
                query: { per_page: CATALOG_PAGE_SIZE, page: number },
                retry: 0,
                signal: AbortSignal.any([signal, AbortSignal.timeout(GITHUB_RELEASE_FETCH_TIMEOUT_MS)]),
            });
            return Array.isArray(releases) ? releases : [];
        };
        // Next prereleases interleave with Electron nightlies; a second page covers a long Electron-only run.
        const first = await page(1);
        if (first.length < CATALOG_PAGE_SIZE || selectNextRelease(first, withdrawnTags)) {
            return first;
        }
        return [...first, ...(await page(2))];
    }

    let catalogResult: { catalog: unknown[]; stale: boolean };
    try {
        catalogResult = await loadNextCatalog({
            cacheKey: JSON.stringify([githubApiBase, githubOwner, githubRepo, [...withdrawnTags]]),
            fetchCatalog: () =>
                fetchReleaseDataWithRetry({ fetchResult: fetchCatalog, shouldRetryResult: (catalog) => catalog.length === 0 }),
            isUsableCatalog: (catalog) => catalog.length > 0,
        });
    } catch (error) {
        console.warn('Unable to fetch the EVB Viewer Next release catalog', {
            message: error instanceof Error ? error.message : String(error),
            outcome: 'temporarily-unavailable',
            statusCode: getReleaseFetchStatusCode(error) ?? undefined,
        });
        // Answer 502 on upstream fetch outages so the desktop updater treats the
        // failure as retryable and keeps any staged download (503 means paused/empty).
        throw createError({
            statusCode: 502,
            statusMessage: 'Unable to fetch the EVB Viewer Next release catalog',
        });
    }

    const selected = selectNextRelease(catalogResult.catalog, withdrawnTags);
    if (!selected) {
        throw unavailable();
    }
    if (catalogResult.stale) {
        setHeader(event, 'x-evb-release-catalog', 'stale');
    }
    return selected;
});
