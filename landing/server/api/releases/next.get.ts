import { createReleaseCatalogLoader, fetchReleaseDataWithRetry, getReleaseFetchStatusCode, parseReleaseTagList } from '@releaseSelection';
import { selectNextRelease, type INextReleaseResponse } from '../../../shared/nextRelease';

interface INextReleaseCatalog {
    releases: unknown[];
    exhausted: boolean;
}

const CATALOG_PAGE_SIZE = 100;
const GITHUB_RELEASE_FETCH_TIMEOUT_MS = 3_200;
const loadNextCatalog = createReleaseCatalogLoader<INextReleaseCatalog>();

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
    const temporarilyUnavailable = () =>
        createError({
            statusCode: 502,
            statusMessage: 'Unable to fetch the EVB Viewer Next release catalog',
        });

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

    async function fetchCatalog(signal: AbortSignal): Promise<INextReleaseCatalog> {
        // ofetch ignores `timeout` when `signal` is supplied, so compose the deadline into `signal`.
        const page = async (number: number): Promise<unknown[]> => {
            const releases = await $fetch<unknown>(releasesUrl, {
                headers,
                query: { per_page: CATALOG_PAGE_SIZE, page: number },
                retry: 0,
                signal: AbortSignal.any([signal, AbortSignal.timeout(GITHUB_RELEASE_FETCH_TIMEOUT_MS)]),
            });
            if (!Array.isArray(releases)) {
                throw new Error(`Unexpected EVB Viewer Next release catalog shape on page ${number}`);
            }
            return releases;
        };
        // Next prereleases interleave with Electron nightlies; a second page covers a long Electron-only run.
        const first = await page(1);
        if (first.length < CATALOG_PAGE_SIZE) {
            return { releases: first, exhausted: true };
        }
        if (selectNextRelease(first, withdrawnTags)) {
            return { releases: first, exhausted: false };
        }
        const second = await page(2);
        return {
            releases: [...first, ...second],
            exhausted: second.length < CATALOG_PAGE_SIZE,
        };
    }

    let catalogResult: { catalog: INextReleaseCatalog; stale: boolean };
    try {
        catalogResult = await loadNextCatalog({
            cacheKey: JSON.stringify([githubApiBase, githubOwner, githubRepo, [...withdrawnTags]]),
            fetchCatalog: () =>
                fetchReleaseDataWithRetry({
                    fetchResult: fetchCatalog,
                    shouldRetryResult: (catalog) => catalog.releases.length === 0,
                }),
            isUsableCatalog: (catalog) =>
                catalog.releases.length > 0 && (catalog.exhausted || selectNextRelease(catalog.releases, withdrawnTags) !== null),
        });
    } catch (error) {
        console.warn('Unable to fetch the EVB Viewer Next release catalog', {
            message: error instanceof Error ? error.message : String(error),
            outcome: 'temporarily-unavailable',
            statusCode: getReleaseFetchStatusCode(error) ?? undefined,
        });
        // Answer 502 on upstream fetch outages so the desktop updater treats the
        // failure as retryable and keeps any staged download (503 means paused/empty).
        throw temporarilyUnavailable();
    }

    const selected = selectNextRelease(catalogResult.catalog.releases, withdrawnTags);
    if (!selected) {
        if (catalogResult.stale || !catalogResult.catalog.exhausted) {
            throw temporarilyUnavailable();
        }
        // As in the Stable feed: a proxy in front of this route can answer 503 too.
        setHeader(event, 'x-evb-release-catalog', 'none-eligible');
        throw unavailable();
    }
    if (catalogResult.stale) {
        setHeader(event, 'x-evb-release-catalog', 'stale');
    }
    return selected;
});
