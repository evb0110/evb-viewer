import { isInstallerAsset } from '@releaseSelection';
import { isNextReleaseAssetName, NEXT_RELEASE_TAG_PREFIX, parseNextReleaseVersion } from './nextRelease';

export const RELEASE_DOWNLOAD_ROUTE_PREFIX = '/api/releases/download';

const RELEASE_PATH_SEGMENT_PATTERN = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,199}$/u;

const ALLOWED_RELEASE_REDIRECT_HOSTS = new Set<string>(['release-assets.githubusercontent.com', 'objects.githubusercontent.com']);

function isValidReleasePathSegment(value: string): boolean {
    return RELEASE_PATH_SEGMENT_PATTERN.test(value) && !value.includes('..');
}

/** EVB Viewer Next and Electron releases never serve each other's installers. */
export function isReleaseDownload(tag: string, asset: string): boolean {
    const isNextTag = tag.startsWith(NEXT_RELEASE_TAG_PREFIX);
    return (
        isValidReleasePathSegment(tag) &&
        isValidReleasePathSegment(asset) &&
        isInstallerAsset(asset) &&
        (!isNextTag || parseNextReleaseVersion(tag) !== null) &&
        isNextTag === isNextReleaseAssetName(asset)
    );
}

export function buildLandingReleaseDownloadPath(tag: string, assetName: string): string {
    return `${RELEASE_DOWNLOAD_ROUTE_PREFIX}/${encodeURIComponent(tag)}/${encodeURIComponent(assetName)}`;
}

/**
 * Rewrites direct github.com release asset URLs onto the landing site's own
 * redirect endpoint so mobile browsers do not hand the link off to the GitHub
 * Android app (which bounces back through a Chrome Custom Tab).
 */
export function toLandingReleaseDownloadHref(downloadUrl: string, repositoryUrl: string): string {
    let parsedDownload: URL;
    let parsedRepository: URL;
    try {
        parsedDownload = new URL(downloadUrl);
        parsedRepository = new URL(repositoryUrl);
    } catch {
        return downloadUrl;
    }

    if (parsedDownload.protocol !== 'https:' || parsedDownload.origin !== parsedRepository.origin) {
        return downloadUrl;
    }

    const repoPrefix = `${parsedRepository.pathname.replace(/\/+$/u, '')}/releases/download/`;
    if (!parsedDownload.pathname.startsWith(repoPrefix)) {
        return downloadUrl;
    }

    const remainder = parsedDownload.pathname.slice(repoPrefix.length);
    const segments = remainder.split('/');
    if (segments.length !== 2 || !segments[0] || !segments[1]) {
        return downloadUrl;
    }

    let tag: string;
    let assetName: string;
    try {
        tag = decodeURIComponent(segments[0]);
        assetName = decodeURIComponent(segments[1]);
    } catch {
        return downloadUrl;
    }

    if (!isReleaseDownload(tag, assetName)) {
        return downloadUrl;
    }

    return buildLandingReleaseDownloadPath(tag, assetName);
}

export function parseAllowedReleaseRedirectUrl(location: string | null, extraAllowedOrigin?: string): string | null {
    if (!location) {
        return null;
    }

    let parsed: URL;
    try {
        parsed = new URL(location);
    } catch {
        return null;
    }

    if (parsed.protocol !== 'https:') {
        return null;
    }

    const hostAllowed =
        ALLOWED_RELEASE_REDIRECT_HOSTS.has(parsed.hostname.toLowerCase()) ||
        (extraAllowedOrigin !== undefined && parsed.origin === extraAllowedOrigin);

    return hostAllowed ? parsed.href : null;
}
