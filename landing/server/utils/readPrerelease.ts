import * as v from 'valibot';
import { createReleaseCatalogLoader, fetchReleaseDataWithRetry, getReleaseFetchStatusCode, parseReleaseTagList } from '@releaseSelection';
import {
    FINAL_NEXT_TAG,
    selectNativeNightly,
    toCompleteRelease,
    type INextReleaseResponse,
    type TNightlyTarget,
} from '../../shared/nextRelease';

interface IPrereleaseCatalog {
    selected: INextReleaseResponse | null;
    empty?: boolean;
    exhausted: boolean;
}

const CATALOG_PAGE_SIZE = 100;
const GITHUB_RELEASE_FETCH_TIMEOUT_MS = 3_200;
// The first EVB Viewer Nightly is from 26 December 2026. GitHub lists published releases
// from new to old, give or take some hours, so a page that ends before this day is the last
// with one. Drafts stand out of order, and an old release alone further up proves nothing.
const NIGHTLY_LINE_START = Date.parse('2026-12-20T00:00:00Z');
const publishedRelease = v.object({ draft: v.literal(false), published_at: v.string() });
// Each loader keeps one stale answer and one in-flight request. A Mac check
// must never evict the cached Next or full desktop response.
const loaders = {
    next: createReleaseCatalogLoader<IPrereleaseCatalog>(),
    mac: createReleaseCatalogLoader<IPrereleaseCatalog>(),
    all: createReleaseCatalogLoader<IPrereleaseCatalog>(),
} as const satisfies Readonly<Record<TNightlyTarget | 'next', ReturnType<typeof createReleaseCatalogLoader<IPrereleaseCatalog>>>>;

function endsBeforeNightlies(releases: unknown[]) {
    const parsed = v.safeParse(publishedRelease, releases.at(-1));
    return parsed.success && Date.parse(parsed.output.published_at) < NIGHTLY_LINE_START;
}

export async function readPrerelease(
    event: Parameters<typeof getQuery>[0],
    target: TNightlyTarget | 'next',
): Promise<INextReleaseResponse> {
    const product = target === 'next' ? 'EVB Viewer Next' : 'EVB Viewer Nightly';
    const config = useRuntimeConfig(event);
    setHeader(event, 'cache-control', 'private, no-store, max-age=0');
    const statusMessage = `Unable to fetch the ${product} release catalog`;

    const api = URL.parse(String(config.githubApiBase || 'https://api.github.com'));
    if (api?.protocol !== 'https:') {
        throw createError({ statusCode: 500, statusMessage: 'GitHub API base URL must use HTTPS' });
    }
    const githubApiBase = api.href.replace(/\/+$/u, '');
    const githubOwner = String(config.githubOwner || 'evb0110');
    const githubRepo = String(config.githubRepo || 'evb-viewer');
    const githubToken = String(config.githubToken || '');
    const withdrawnTags = new Set(parseReleaseTagList(String(config.releaseWithdrawnTags || '')));
    const headers: Record<string, string> = {
        accept: 'application/vnd.github+json',
        'x-github-api-version': '2022-11-28',
    };
    if (githubToken && api.hostname === 'api.github.com') {
        headers.authorization = `Bearer ${githubToken}`;
    }
    const releasesUrl = `${githubApiBase}/repos/${encodeURIComponent(githubOwner)}/${encodeURIComponent(githubRepo)}/releases`;

    async function fetchCatalog(signal: AbortSignal): Promise<IPrereleaseCatalog> {
        const get = (url: string, query?: Record<string, number>) =>
            $fetch<unknown>(url, {
                headers,
                ...(query && { query }),
                retry: 0,
                signal: AbortSignal.any([signal, AbortSignal.timeout(GITHUB_RELEASE_FETCH_TIMEOUT_MS)]),
            });
        if (target === 'next') {
            const release = await get(`${releasesUrl}/tags/${FINAL_NEXT_TAG}`);
            return { selected: toCompleteRelease(release, withdrawnTags, target), exhausted: true };
        }
        // A run of other products can fill the first page.
        for (const page of [1, 2]) {
            const releases = await get(releasesUrl, { per_page: CATALOG_PAGE_SIZE, page });
            if (!Array.isArray(releases)) {
                throw new Error(`Unexpected ${product} release catalog shape on page ${page}`);
            }
            const selected = selectNativeNightly(releases, withdrawnTags, target);
            const exhausted = releases.length < CATALOG_PAGE_SIZE || endsBeforeNightlies(releases);
            if (selected || exhausted) {
                return { selected, exhausted, empty: page === 1 && !releases.length };
            }
        }
        return { selected: null, exhausted: false };
    }

    let catalogResult: { catalog: IPrereleaseCatalog; stale: boolean };
    try {
        catalogResult = await loaders[target]({
            cacheKey: JSON.stringify([githubApiBase, githubOwner, githubRepo, [...withdrawnTags]]),
            fetchCatalog: () =>
                fetchReleaseDataWithRetry({
                    fetchResult: fetchCatalog,
                    shouldRetryResult: (catalog) => catalog.empty === true,
                }),
            isUsableCatalog: (catalog) => !catalog.empty && (catalog.exhausted || catalog.selected !== null),
        });
    } catch (error) {
        console.warn(statusMessage, {
            message: error instanceof Error ? error.message : String(error),
            outcome: 'temporarily-unavailable',
            statusCode: getReleaseFetchStatusCode(error) ?? undefined,
        });
        // Answer 502 on upstream fetch outages so the desktop updater treats the
        // failure as retryable and keeps any staged download (503 means paused/empty).
        throw createError({ statusCode: 502, statusMessage });
    }

    const { selected } = catalogResult.catalog;
    if (!selected) {
        if (catalogResult.stale || !catalogResult.catalog.exhausted) {
            throw createError({ statusCode: 502, statusMessage });
        }
        // As in the Stable feed: a proxy in front of this route can answer 503 too.
        setHeader(event, 'x-evb-release-catalog', 'none-eligible');
        throw createError({ statusCode: 503, statusMessage: `No ${product} release is currently available` });
    }
    if (catalogResult.stale) {
        setHeader(event, 'x-evb-release-catalog', 'stale');
    }
    return selected;
}
