import * as v from 'valibot';
import {
    MAC_ONLY_MARKER,
    NATIVE_MARKER,
    RELEASE_CHANNELS,
    compareSemverTags,
    isReleaseTagForChannel,
} from '@contracts/releaseChannels.mjs';
import { createApkChecksumLoader } from '../../utils/apkChecksums';
import { githubAssetsMatchNightlyWitness, readActiveNightlyWitness, type INightlyReleaseWitness } from '@evb/releaseSelection/server';
import { isIsoTimestamp, type TIsoTimestamp } from '@contracts/timestamps';
import {
    createReleaseCatalogLoader,
    fetchReleaseDataWithRetry,
    getReleaseFetchStatusCode,
    getMissingConfiguredReleaseTags,
    detectArchitecture,
    detectPlatform,
    getAssetExtension,
    isEligibleChannelRelease,
    isInstallerAsset,
    normalizeInstallers,
    normalizeCanaryPercent,
    parseReleaseTagList,
    selectReleaseForRollout,
    type ILatestReleaseResponse,
    type IReleaseInstaller,
    type IUpdateFileDigest,
} from '@releaseSelection';

interface IGithubReleaseAsset {
    id: number;
    name: string;
    browser_download_url: string;
    size: number;
    updated_at: string;
    content_type: string;
    digest?: string | null;
}

/** A GitHub asset whose wire timestamp has been checked against the ISO contract. */
type TDatedReleaseAsset = IGithubReleaseAsset & { updated_at: TIsoTimestamp };

const RELEASE_COHORT_COOKIE = 'evb_release_cohort';
const RELEASE_COHORT_MAX_AGE_SECONDS = 90 * 24 * 60 * 60;
const channelQuery = v.optional(v.picklist(RELEASE_CHANNELS), 'stable');
const stableBuild = v.object({
    os: v.picklist(['macos', 'windows', 'linux']),
    arch: v.picklist(['x64', 'arm64']),
});
const loadStableCatalog = createReleaseCatalogLoader<TPublishedGithubRelease[]>();
const RECENT_RELEASE_COUNT = 5;
const CATALOG_PAGE_SIZE = 100;
const loadOptionalPins = createReleaseCatalogLoader<TPublishedGithubRelease[]>({ staleForMs: 0 });
const PIN_TIMEOUT_MS = 500;
const GITHUB_RELEASE_FETCH_TIMEOUT_MS = 3_200;
const MIRROR_PROBE_TIMEOUT_MS = 1_200;
// Nightly witness reads traverse two sequential HTTPS hops (mirror 307 redirect
// plus signed object GET) and must not share the single-hop HEAD probe budget.
const NIGHTLY_WITNESS_TIMEOUT_MS = 3_200;
// Mirror objects are immutable for as long as the tag stays in the retained
// window, so a hit stays true; a miss is rechecked soon because a mirror copy
// can land after promotion (the Windows ARM64 installer, or a repaired transfer).
const MIRROR_PROBE_HIT_TTL_MS = 60 * 60_000;
const MIRROR_PROBE_MISS_TTL_MS = 5 * 60_000;
const MIRROR_PROBE_CACHE_LIMIT = 32;
const getApkChecksums = createApkChecksumLoader();
const mirrorProbeCache = new Map<
    string,
    {
        available: boolean;
        checkedAt: number;
    }
>();

function readCachedMirrorProbe(url: string, now: number) {
    const cached = mirrorProbeCache.get(url);
    if (!cached) {
        return null;
    }
    const ttlMs = cached.available ? MIRROR_PROBE_HIT_TTL_MS : MIRROR_PROBE_MISS_TTL_MS;
    return now - cached.checkedAt <= ttlMs ? cached.available : null;
}

function recordMirrorProbe(url: string, available: boolean, now: number) {
    if (mirrorProbeCache.size >= MIRROR_PROBE_CACHE_LIMIT) {
        for (const [cachedUrl, entry] of mirrorProbeCache) {
            if (now - entry.checkedAt > MIRROR_PROBE_MISS_TTL_MS) {
                mirrorProbeCache.delete(cachedUrl);
            }
        }
        // Every entry is still fresh, so the limit only holds if the oldest
        // one goes. Re-inserting below keeps the order by probe time.
        const oldestUrl = mirrorProbeCache.keys().next().value;
        if (mirrorProbeCache.size >= MIRROR_PROBE_CACHE_LIMIT && oldestUrl !== undefined) {
            mirrorProbeCache.delete(oldestUrl);
        }
    }
    mirrorProbeCache.delete(url);
    mirrorProbeCache.set(url, {
        available,
        checkedAt: now,
    });
}

async function isOnReleaseMirror(url: string) {
    const now = Date.now();
    const cached = readCachedMirrorProbe(url, now);
    if (cached !== null) {
        return cached;
    }

    let available = false;
    try {
        const response = await fetch(url, {
            method: 'HEAD',
            signal: AbortSignal.timeout(MIRROR_PROBE_TIMEOUT_MS),
        });
        available = response.ok;
    } catch (error) {
        // A mirror that cannot answer costs the visitor nothing: the GitHub
        // download link is always rendered next to it.
        console.warn('Unable to probe the release mirror', {
            message: error instanceof Error ? error.message : String(error),
            outcome: 'mirror-link-omitted',
            url,
        });
    }
    recordMirrorProbe(url, available, now);
    return available;
}

async function resolveMirrorDownloadUrl(tag: string, assetName: string, mirrorBaseUrl: string) {
    if (!mirrorBaseUrl) {
        return null;
    }
    const url = `${mirrorBaseUrl}/${encodeURIComponent(tag)}/${encodeURIComponent(assetName)}`;
    return (await isOnReleaseMirror(url)) ? url : null;
}

function parseHttpsUrl(value: string): string | null {
    try {
        const url = new URL(value);
        return url.protocol === 'https:' ? url.href.replace(/\/+$/u, '') : null;
    } catch {
        return null;
    }
}

function getReleaseCohortKey(event: Parameters<typeof getCookie>[0]) {
    const existingCohort = getCookie(event, RELEASE_COHORT_COOKIE);
    const isValidExisting = Boolean(existingCohort && /^[a-f\d-]{16,64}$/iu.test(existingCohort));
    const cohortKey = isValidExisting ? (existingCohort as string) : crypto.randomUUID();
    const isProduction = process.env.NODE_ENV === 'production';

    // Keep one cohort across pages and expire the legacy endpoint-scoped cookie.
    setCookie(event, RELEASE_COHORT_COOKIE, cohortKey, {
        httpOnly: true,
        maxAge: RELEASE_COHORT_MAX_AGE_SECONDS,
        path: '/',
        sameSite: 'lax',
        secure: isProduction,
    });
    setCookie(event, RELEASE_COHORT_COOKIE, '', {
        httpOnly: true,
        maxAge: 0,
        path: '/api/releases/latest',
        sameSite: 'lax',
        secure: isProduction,
    });
    return cohortKey;
}

interface IGithubRelease {
    draft?: boolean;
    prerelease?: boolean;
    tag_name: string;
    // GitHub omits the name of an untitled release and the publish date of a draft.
    name: string | null;
    published_at: string | null;
    html_url: string;
    assets?: IGithubReleaseAsset[];
}

/** A GitHub release whose wire timestamp has been checked against the ISO contract. */
type TPublishedGithubRelease = IGithubRelease & { published_at: TIsoTimestamp };

function isPublishedGithubRelease(release: IGithubRelease): release is TPublishedGithubRelease {
    return isIsoTimestamp(release.published_at);
}

function isMacOnly(release: IGithubRelease) {
    return release.assets?.some(({ name }) => name === MAC_ONLY_MARKER) ?? false;
}

async function toInstallers(release: IGithubRelease, mirrorBaseUrl: string, witness?: INightlyReleaseWitness) {
    const manifest = release.assets?.find((asset) => asset.name === 'SHA256SUMS');
    const manifestUrl = manifest && parseHttpsUrl(manifest.browser_download_url);
    const checksums =
        !witness && manifestUrl && release.assets?.some((asset) => getAssetExtension(asset.name) === 'apk')
            ? getApkChecksums(JSON.stringify([release.tag_name, manifestUrl, manifest.updated_at]), manifestUrl)
            : null;
    const installers = await Promise.all(
        (release.assets ?? [])
            .filter(
                (asset): asset is TDatedReleaseAsset =>
                    isInstallerAsset(asset.name) && parseHttpsUrl(asset.browser_download_url) !== null && isIsoTimestamp(asset.updated_at),
            )
            .map(async (asset) => {
                const mirrorDownloadUrl = await resolveMirrorDownloadUrl(release.tag_name, asset.name, mirrorBaseUrl);
                const extension = getAssetExtension(asset.name);
                const sha256 =
                    extension === 'apk' ? (witness?.assets.get(asset.name)?.sha256 ?? (await checksums)?.get(asset.name)) : undefined;
                const installer: IReleaseInstaller = {
                    ...(sha256 ? { sha256 } : {}),
                    id: asset.id,
                    name: asset.name,
                    downloadUrl: asset.browser_download_url,
                    ...(mirrorDownloadUrl ? { mirrorDownloadUrl } : {}),
                    size: asset.size,
                    updatedAt: asset.updated_at,
                    contentType: asset.content_type,
                    extension,
                    platform: detectPlatform(asset.name),
                    arch: detectArchitecture(asset.name),
                };
                return installer;
            }),
    );

    return normalizeInstallers(installers);
}

const GITHUB_SHA256 = /^sha256:([a-f0-9]{64})$/u;
const UPDATE_FEED = /^latest-(?:mac|win-(?:x64|arm64))\.yml$/u;
const UPDATE_PACKAGE = /-(?:arm64\.zip|(?:x64|arm64)-setup\.exe|(?:amd64|arm64)\.deb)$/u;

/** Only digests that GitHub computed itself. A file without one is left out. */
function toUpdateFiles(release: IGithubRelease): IUpdateFileDigest[] {
    return (release.assets ?? []).flatMap(({ name, size, digest }) => {
        const sha256 = GITHUB_SHA256.exec(digest ?? '')?.[1];
        return sha256 && (name === NATIVE_MARKER || UPDATE_FEED.test(name) || UPDATE_PACKAGE.test(name)) ? [{ name, size, sha256 }] : [];
    });
}

async function releaseResponse(
    release: TPublishedGithubRelease,
    releaseMirrorBaseUrl: string,
    githubOwner: string,
    githubRepo: string,
    witness?: INightlyReleaseWitness,
): Promise<ILatestReleaseResponse> {
    return {
        release: {
            tag: release.tag_name,
            name: release.name ?? release.tag_name,
            publishedAt: release.published_at,
            htmlUrl:
                parseHttpsUrl(release.html_url) ??
                `https://github.com/${encodeURIComponent(githubOwner)}/${encodeURIComponent(githubRepo)}/releases/tag/${encodeURIComponent(release.tag_name)}`,
        },
        assets: await toInstallers(release, releaseMirrorBaseUrl, witness),
        ...(witness ? {} : { updateFiles: toUpdateFiles(release) }),
        recommendation: {
            platform: 'unknown',
            arch: 'unknown',
            assetId: null,
        },
    };
}

export default defineEventHandler(async (event): Promise<ILatestReleaseResponse> => {
    const config = useRuntimeConfig(event);
    setHeader(event, 'cache-control', 'private, no-store, max-age=0');

    const parsed = v.safeParse(channelQuery, getQuery(event).channel);
    if (!parsed.success) {
        throw createError({ statusCode: 400, statusMessage: 'Expected a single stable or nightly release channel' });
    }
    const channel = parsed.output;

    const githubApiBase = parseHttpsUrl(String(config.githubApiBase || 'https://api.github.com'));
    if (!githubApiBase) {
        throw createError({
            statusCode: 500,
            statusMessage: 'GitHub API base URL must use HTTPS',
        });
    }
    const githubOwner = String(config.githubOwner || 'evb0110');
    const githubRepo = String(config.githubRepo || 'evb-viewer');
    const githubToken = String(config.githubToken || '');
    const releaseMirrorBaseUrl =
        parseHttpsUrl(String(channel === 'nightly' ? config.releaseNightlyMirrorBaseUrl : config.releaseMirrorBaseUrl)) ?? '';
    const stableTags = parseReleaseTagList(String(config.releaseStableTags || ''));
    const canaryTag = String(config.releaseCanaryTag || '').trim() || null;
    const withdrawnTags = new Set(parseReleaseTagList(String(config.releaseWithdrawnTags || '')));
    const macCanary = String(config.releaseMacCanaryTag || '').trim();
    const windows = String(config.releaseWindowsTag || '').trim();
    const linux = String(config.releaseLinuxTag || '').trim();
    const partial = (item: IGithubRelease) => isMacOnly(item) || item.tag_name === macCanary;
    const configuredTags = Array.from(new Set([...stableTags, ...(canaryTag ? [canaryTag] : [])])).filter((tag) =>
        isReleaseTagForChannel(tag, 'stable'),
    );

    const headers: Record<string, string> = {
        accept: 'application/vnd.github+json',
        'x-github-api-version': '2022-11-28',
    };

    if (githubToken && new URL(githubApiBase).hostname.toLowerCase() === 'api.github.com') {
        headers.authorization = `Bearer ${githubToken}`;
    }

    const githubRepositoryApiUrl = `${githubApiBase}/repos/${encodeURIComponent(githubOwner)}/${encodeURIComponent(githubRepo)}`;

    if (channel === 'nightly') {
        const unavailable = () => {
            setHeader(event, 'x-evb-release-catalog', 'none-eligible');
            return createError({ statusCode: 503, statusMessage: 'No nightly release is currently available' });
        };
        const witness = await readActiveNightlyWitness(releaseMirrorBaseUrl, withdrawnTags, NIGHTLY_WITNESS_TIMEOUT_MS);
        if (!witness) {
            throw unavailable();
        }
        // Read only the activated tag, live. An unactivated newer prerelease
        // cannot displace it, and a cached catalog cannot resurrect a withdrawal.
        let release: IGithubRelease;
        try {
            release = await $fetch<IGithubRelease>(`${githubRepositoryApiUrl}/releases/tags/${encodeURIComponent(witness.tag)}`, {
                headers,
                retry: 0,
                signal: AbortSignal.timeout(GITHUB_RELEASE_FETCH_TIMEOUT_MS),
            });
        } catch (error) {
            if (getReleaseFetchStatusCode(error) === 404) {
                throw unavailable();
            }
            throw createError({
                statusCode: 502,
                statusMessage: 'Nightly release catalog is temporarily unavailable',
            });
        }
        if (
            !release ||
            release.tag_name !== witness.tag ||
            release.draft !== false ||
            !isPublishedGithubRelease(release) ||
            !isEligibleChannelRelease(release, 'nightly', withdrawnTags) ||
            !Array.isArray(release.assets) ||
            !(await githubAssetsMatchNightlyWitness(release.assets, witness, NIGHTLY_WITNESS_TIMEOUT_MS))
        ) {
            throw unavailable();
        }
        return releaseResponse(release, releaseMirrorBaseUrl, githubOwner, githubRepo, witness);
    }

    async function fetchReleaseCatalog(signal: AbortSignal): Promise<TPublishedGithubRelease[]> {
        // ofetch ignores `timeout` when `signal` is supplied, so compose the
        // per-attempt deadline into `signal` directly via AbortSignal.any.
        const page = (number: number, size = CATALOG_PAGE_SIZE) =>
            $fetch<IGithubRelease[]>(`${githubRepositoryApiUrl}/releases`, {
                headers,
                query: { per_page: size, page: number },
                retry: 0,
                signal: AbortSignal.any([signal, AbortSignal.timeout(GITHUB_RELEASE_FETCH_TIMEOUT_MS)]),
            });
        // GitHub includes every asset for every release. Automatic rollout uses
        // the first eligible tag in order, so usually a small prefix suffices.
        const hasStable = (releases: IGithubRelease[]) =>
            releases.some(
                (release) =>
                    !partial(release) && isPublishedGithubRelease(release) && isEligibleChannelRelease(release, 'stable', withdrawnTags),
            );
        if (configuredTags.length === 0) {
            const recent = await page(1, RECENT_RELEASE_COUNT);
            if (recent.length < RECENT_RELEASE_COUNT || hasStable(recent)) {
                return recent.filter(isPublishedGithubRelease);
            }
        }
        // Fall back to the original two full pages for a long run of nightlies.
        let releases = await page(1);
        if (releases.length === CATALOG_PAGE_SIZE && stableTags.length === 0 && !hasStable(releases)) {
            releases = [...releases, ...(await page(2))];
        }
        const exactReleases = await Promise.all(
            getMissingConfiguredReleaseTags(releases, configuredTags).map(async (tag) => {
                try {
                    return await $fetch<IGithubRelease>(`${githubRepositoryApiUrl}/releases/tags/${encodeURIComponent(tag)}`, {
                        headers,
                        retry: 0,
                        signal: AbortSignal.any([signal, AbortSignal.timeout(GITHUB_RELEASE_FETCH_TIMEOUT_MS)]),
                    });
                } catch (error) {
                    if (getReleaseFetchStatusCode(error) === 404) {
                        return null;
                    }
                    throw error;
                }
            }),
        );
        return [...releases, ...exactReleases.filter((release) => release !== null)].filter(isPublishedGithubRelease);
    }

    let catalogResult: {
        catalog: TPublishedGithubRelease[];
        stale: boolean;
    };
    try {
        const cacheKey = JSON.stringify([githubApiBase, githubOwner, githubRepo, configuredTags, [...withdrawnTags]]);
        catalogResult = await loadStableCatalog({
            cacheKey,
            fetchCatalog: async () => {
                return fetchReleaseDataWithRetry({
                    fetchResult: fetchReleaseCatalog,
                    shouldRetryResult: (catalog) => catalog.length === 0,
                });
            },
            isUsableCatalog: (catalog) => catalog.length > 0,
        });
    } catch (error) {
        console.warn('Unable to fetch release catalog', {
            message: error instanceof Error ? error.message : String(error),
            outcome: 'temporarily-unavailable',
            statusCode: getReleaseFetchStatusCode(error) ?? undefined,
            statusMessage: typeof error === 'object' && error && 'statusMessage' in error ? error.statusMessage : undefined,
        });
        throw createError({
            statusCode: 502,
            statusMessage: 'Release catalog is temporarily unavailable',
        });
    }

    // A client cannot search an older tag after receiving a release without its feed.
    const cohort = getReleaseCohortKey(event);
    const catalog = catalogResult.catalog;
    const release = selectReleaseForRollout(
        catalog.filter((item) => !partial(item)),
        {
            canaryPercent: normalizeCanaryPercent(String(config.releaseCanaryPercent || '0')),
            canaryTag,
            stableTags,
            withdrawnTags,
        },
        cohort,
    );
    if (!release) {
        // Tells a withdrawal from a proxy 503 outage.
        setHeader(event, 'x-evb-release-catalog', 'none-eligible');
        throw createError({
            statusCode: 503,
            statusMessage:
                stableTags.length > 0 ? 'No configured stable release is currently available' : 'No public release is currently available',
        });
    }
    if (catalogResult.stale) {
        setHeader(event, 'x-evb-release-catalog', 'stale');
    }
    const query = getQuery(event);
    const target = v.safeParse(stableBuild, query);
    const newer = (tag: string) => isReleaseTagForChannel(tag, 'stable') && compareSemverTags(tag, release.tag_name) > 0;
    // Resolve optional pins only after the common release is available. A slow
    // tag must never consume the common catalog's retry budget or poison its cache.
    const tags = { macos: macCanary, windows, linux };
    const downloads = query.view === 'downloads' && query.os === undefined && query.arch === undefined;
    const supported = target.success && (target.output.os !== 'macos' || target.output.arch === 'arm64');
    const requested = supported ? [tags[target.output.os]] : downloads ? Object.values(tags) : [];
    const missing = getMissingConfiguredReleaseTags(
        catalog,
        requested.filter((tag) => newer(tag) && !withdrawnTags.has(tag)),
    );
    const pins = [...catalog];
    if (stableTags.length && missing.length) {
        const result = await loadOptionalPins({
            cacheKey: JSON.stringify([githubRepositoryApiUrl, missing]),
            fetchCatalog: async () => {
                const results = await Promise.all(
                    missing.map(async (tag) => {
                        try {
                            const item = await fetchReleaseDataWithRetry({
                                retries: 0,
                                totalTimeoutMs: PIN_TIMEOUT_MS,
                                fetchResult: (signal) =>
                                    $fetch<IGithubRelease>(githubRepositoryApiUrl + '/releases/tags/' + encodeURIComponent(tag), {
                                        headers,
                                        retry: 0,
                                        signal,
                                    }),
                            });
                            if (item.tag_name !== tag || !isPublishedGithubRelease(item)) {
                                throw new Error('Invalid optional release');
                            }
                            return item;
                        } catch (error) {
                            console.warn('Optional Stable release unavailable', { tag, status: getReleaseFetchStatusCode(error) });
                            return null;
                        }
                    }),
                );
                return results.filter((item) => item !== null);
            },
        });
        pins.push(...result.catalog);
    }
    const offer = (os: 'windows' | 'linux' | 'macos', downloads: boolean) => {
        const mac = os === 'macos';
        const tag = tags[os];
        if (!stableTags.length || !newer(tag)) {
            return release;
        }
        const pinned = pins.find((item) => item.tag_name === tag && isMacOnly(item) === mac);
        if (!pinned || !isEligibleChannelRelease(pinned, 'stable', withdrawnTags)) {
            return release;
        }
        // The disk image is required for admin installs, but is not a relayed update file.
        const names = new Set(
            (mac
                ? (pinned.assets ?? []).filter(
                      ({ size, digest }) => Number.isSafeInteger(size) && size > 0 && GITHUB_SHA256.test(digest ?? ''),
                  )
                : toUpdateFiles(pinned)
            ).map(({ name }) => name),
        );
        const base = 'EVB-Viewer-' + tag.slice(1) + '-';
        const required = mac
            ? ['latest-mac.yml', base + 'arm64.zip', base + 'arm64.dmg']
            : os === 'windows'
              ? ['latest-win-x64.yml', 'latest-win-arm64.yml', base + 'x64-setup.exe', base + 'arm64-setup.exe']
              : [base + 'amd64.deb', base + 'arm64.deb'];
        if (!required.every((name) => names.has(name))) {
            return release;
        }
        if (!mac || downloads) {
            return pinned;
        }
        return (
            selectReleaseForRollout(
                [pinned, release],
                {
                    canaryPercent: normalizeCanaryPercent(String(config.releaseMacCanaryPercent || '0')),
                    canaryTag: tag,
                    stableTags: [release.tag_name],
                    withdrawnTags,
                },
                cohort,
            ) ?? release
        );
    };
    if (supported) {
        return releaseResponse(offer(target.output.os, false), releaseMirrorBaseUrl, githubOwner, githubRepo);
    }
    const response = await releaseResponse(release, releaseMirrorBaseUrl, githubOwner, githubRepo);
    if (downloads) {
        for (const os of ['macos', 'windows', 'linux'] as const) {
            const selected = offer(os, true);
            if (selected === release) {
                continue;
            }
            const assets = (await toInstallers(selected, releaseMirrorBaseUrl)).filter((asset) => asset.platform === os);
            if (assets.length) {
                response.assets = normalizeInstallers([
                    ...response.assets.filter((asset) => asset.platform !== os),
                    ...assets.map((asset) => ({ ...asset, releaseTag: selected.tag_name })),
                ]);
            }
        }
    }
    return response;
});
