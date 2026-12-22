import { parseNightlyTag } from '@contracts/releaseChannels.mjs';
import { nativeInstallerNames, type INativeTarget } from '../nativeArtifacts';

export const GITHUB_OWNER = 'evb0110';
export const GITHUB_REPO = 'evb-viewer';

/**
 * Route layout, kept equal to `Endpoints::loopback` in desktop/updater/src/transport.rs.
 * Each value is a path on either listener's origin.
 */
export const PRIVATE_FEED_ROUTES = {
    landingLatest: '/landing/api/releases/latest',
    landingNext: '/landing/api/releases/next',
    landingDownload: '/landing/api/releases/download',
    githubApi: '/api',
    githubReleaseByTag: `/api/repos/${GITHUB_OWNER}/${GITHUB_REPO}/releases/tags/`,
    githubDownloadBase: '/gh',
    githubDownload: `/gh/${GITHUB_OWNER}/${GITHUB_REPO}/releases/download/`,
    githubAssets: '/assets/',
    stableMirrorPublic: '/mirror/releases/',
    stableMirrorObjects: '/objects/releases/',
    stableMirrorPointer: '/mirror/channels/stable.json',
    nightlyMirrorPublic: '/mirror/nightly/releases/',
    nightlyMirrorObjects: '/objects/nightly/releases/',
    nightlyMirrorPointer: '/mirror/nightly/channels/nightly.json',
    control: '/control/',
} as const satisfies Readonly<Record<string, string>>;

export function installerFiles({ platform, arch }: INativeTarget, tag: string) {
    const parsed = tag.startsWith('next-v') ? parseNightlyTag(tag.slice('next-'.length)) : null;
    if (!parsed || parsed.baseVersion !== '0.0.1' || ![2, 3, 4].includes(parsed.sequence)) {
        throw new Error('Only the private Next slots can enter this rehearsal');
    }
    return nativeInstallerNames({ platform, arch }, tag.slice('next-v'.length));
}
