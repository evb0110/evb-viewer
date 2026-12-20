import { isInstallerAsset } from '@releaseSelection';
import { isNextReleaseAssetName, NEXT_RELEASE_TAG_PREFIX, parseNextReleaseVersion } from '../../../../../shared/nextRelease';
import { isValidReleasePathSegment, parseAllowedReleaseRedirectUrl } from '../../../../../shared/releaseDownloadRoute';

const DEFAULT_GITHUB_DOWNLOAD_BASE = 'https://github.com';
const GITHUB_DOWNLOAD_RESOLVE_TIMEOUT_MS = 3_200;

function parseHttpsBaseUrl(value: string): string | null {
    try {
        const url = new URL(value);
        return url.protocol === 'https:' ? url.href.replace(/\/+$/u, '') : null;
    } catch {
        return null;
    }
}

export default defineEventHandler(async (event) => {
    setHeader(event, 'cache-control', 'private, no-store, max-age=0');

    const rawTag = getRouterParam(event, 'tag') ?? '';
    const rawAsset = getRouterParam(event, 'asset') ?? '';
    let tag: string;
    let asset: string;
    try {
        tag = decodeURIComponent(rawTag);
        asset = decodeURIComponent(rawAsset);
    } catch {
        throw createError({
            statusCode: 400,
            statusMessage: 'Invalid release asset path',
        });
    }

    // EVB Viewer Next and Electron releases never serve each other's installers.
    const isNextTag = tag.startsWith(NEXT_RELEASE_TAG_PREFIX);
    if (
        !isValidReleasePathSegment(tag) ||
        !isValidReleasePathSegment(asset) ||
        !isInstallerAsset(asset) ||
        (isNextTag && parseNextReleaseVersion(tag) === null) ||
        isNextTag !== isNextReleaseAssetName(asset)
    ) {
        throw createError({
            statusCode: 400,
            statusMessage: 'Invalid release asset path',
        });
    }

    const config = useRuntimeConfig(event);
    const githubDownloadBase = parseHttpsBaseUrl(String(config.githubDownloadBase || DEFAULT_GITHUB_DOWNLOAD_BASE));
    if (!githubDownloadBase) {
        throw createError({
            statusCode: 500,
            statusMessage: 'GitHub download base URL must use HTTPS',
        });
    }

    const githubOwner = String(config.githubOwner || 'evb0110');
    const githubRepo = String(config.githubRepo || 'evb-viewer');
    const canonicalGithubUrl = `${githubDownloadBase}/${encodeURIComponent(githubOwner)}/${encodeURIComponent(githubRepo)}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(asset)}`;
    const extraAllowedOrigin = githubDownloadBase !== DEFAULT_GITHUB_DOWNLOAD_BASE ? new URL(githubDownloadBase).origin : undefined;

    let resolvedRedirectUrl: string | null = null;
    let notFound = false;
    try {
        // Resolve GitHub's signed asset redirect server-side so mobile browsers
        // download straight from release-assets.githubusercontent.com instead of
        // triggering GitHub's Android App Link and Chrome Custom Tab handoff.
        const response = await fetch(canonicalGithubUrl, {
            method: 'HEAD',
            redirect: 'manual',
            signal: AbortSignal.timeout(GITHUB_DOWNLOAD_RESOLVE_TIMEOUT_MS),
        });

        if (response.status === 404) {
            notFound = true;
        } else if (response.status >= 300 && response.status < 400) {
            resolvedRedirectUrl = parseAllowedReleaseRedirectUrl(response.headers.get('location'), extraAllowedOrigin);
        }
    } catch (error) {
        console.warn('Unable to resolve direct release asset redirect', {
            asset,
            message: error instanceof Error ? error.message : String(error),
            outcome: 'fallback-to-github',
            tag,
        });
    }

    if (notFound) {
        throw createError({
            statusCode: 404,
            statusMessage: 'Release asset not found',
        });
    }

    return sendRedirect(event, resolvedRedirectUrl ?? canonicalGithubUrl, 302);
});
