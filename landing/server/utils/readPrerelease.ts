import * as v from 'valibot';
import { createReleaseCatalogLoader, fetchReleaseDataWithRetry, getReleaseFetchStatusCode, parseReleaseTagList } from '@releaseSelection';
import { selectPrerelease, type INextReleaseResponse, type TPrereleaseTarget } from '../../shared/nextRelease';

interface IPrereleaseCatalog {
    releases: unknown[];
    exhausted: boolean;
}

const CATALOG_PAGE_SIZE = 100;
const MAX_CATALOG_PAGES = 8;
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
} as const satisfies Readonly<Record<TPrereleaseTarget, ReturnType<typeof createReleaseCatalogLoader<IPrereleaseCatalog>>>>;

function endsBeforeNightlies(releases: unknown[]) {
    const parsed = v.safeParse(publishedRelease, releases.at(-1));
    return parsed.success && Date.parse(parsed.output.published_at) < NIGHTLY_LINE_START;
}

function parseHttpsUrl(value: string): string | null {
    try {
        const url = new URL(value);
        return url.protocol === 'https:' ? url.href.replace(/\/+$/u, '') : null;
    } catch {
        return null;
    }
}

export async function readPrerelease(event: Parameters<typeof getQuery>[0], target: TPrereleaseTarget): Promise<INextReleaseResponse> {
    const product = target === 'next' ? 'EVB Viewer Next' : 'EVB Viewer Nightly';
    const config = useRuntimeConfig(event);
    setHeader(event, 'cache-control', 'private, no-store, max-age=0');
    const unavailable = () => createError({ statusCode: 503, statusMessage: `No ${product} release is currently available` });
    const temporarilyUnavailable = () =>
        createError({
            statusCode: 502,
            statusMessage: `Unable to fetch the ${product} release catalog`,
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

    async function fetchCatalog(signal: AbortSignal): Promise<IPrereleaseCatalog> {
        // ofetch ignores `timeout` when `signal` is supplied, so compose the deadline into `signal`.
        const page = async (number: number): Promise<unknown[]> => {
            const releases = await $fetch<unknown>(releasesUrl, {
                headers,
                query: { per_page: CATALOG_PAGE_SIZE, page: number },
                retry: 0,
                signal: AbortSignal.any([signal, AbortSignal.timeout(GITHUB_RELEASE_FETCH_TIMEOUT_MS)]),
            });
            if (!Array.isArray(releases)) {
                throw new Error(`Unexpected ${product} release catalog shape on page ${number}`);
            }
            return releases;
        };
        const isLast = (releases: unknown[]) => releases.length < CATALOG_PAGE_SIZE || (target !== 'next' && endsBeforeNightlies(releases));
        // A run of other products can fill the first page.
        const releases: unknown[] = [];
        for (let number = 1; number <= MAX_CATALOG_PAGES; number++) {
            const found = await page(number);
            releases.push(...found);
            if (isLast(found)) {
                return { releases, exhausted: true };
            }
            if (selectPrerelease(releases, withdrawnTags, target)) {
                return { releases, exhausted: false };
            }
        }
        return { releases, exhausted: false };
    }

    let catalogResult: { catalog: IPrereleaseCatalog; stale: boolean };
    try {
        catalogResult = await loaders[target]({
            cacheKey: JSON.stringify([githubApiBase, githubOwner, githubRepo, [...withdrawnTags]]),
            fetchCatalog: () =>
                fetchReleaseDataWithRetry({
                    fetchResult: fetchCatalog,
                    shouldRetryResult: (catalog) => catalog.releases.length === 0,
                }),
            isUsableCatalog: (catalog) =>
                catalog.releases.length > 0 && (catalog.exhausted || selectPrerelease(catalog.releases, withdrawnTags, target) !== null),
        });
    } catch (error) {
        console.warn(`Unable to fetch the ${product} release catalog`, {
            message: error instanceof Error ? error.message : String(error),
            outcome: 'temporarily-unavailable',
            statusCode: getReleaseFetchStatusCode(error) ?? undefined,
        });
        // Answer 502 on upstream fetch outages so the desktop updater treats the
        // failure as retryable and keeps any staged download (503 means paused/empty).
        throw temporarilyUnavailable();
    }

    const selected = selectPrerelease(catalogResult.catalog.releases, withdrawnTags, target);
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
}
