export {
    buildClientProfile,
    detectArchitecture,
    detectBrowserOnlyPlatform,
    detectPlatform,
    compareInstallersForSelect,
    formatArch,
    formatExtension,
    formatFileSize,
    formatInstallerArchLabel,
    formatInstallerLabel,
    formatInstallerMeta,
    formatInstallerVariantLabel,
    formatPlatform,
    getAssetExtension,
    INSTALLER_PLATFORM_ORDER,
    isInstallerAsset,
    isUnsupportedBrowserPlatform,
    normalizeInstallers,
    parseArchitectureHint,
    parsePlatformHint,
    parseUserAgent,
    recommendInstaller,
} from '@releaseSelection/releaseSelection';

export type {
    ILatestReleaseResponse,
    IReleaseInstaller,
    IReleaseSummary,
    IUpdateFileDigest,
    IUserAgentProfile,
    TReleaseArch,
    TReleasePlatform,
} from '@contracts/release';

export {
    createReleaseCatalogLoader,
    fetchReleaseDataWithRetry,
    getReleaseFetchStatusCode,
    getMissingConfiguredReleaseTags,
    parseRetryAfterMs,
    shouldRetryReleaseFetch,
} from '@releaseSelection/latestReleaseRetry';

export {
    isEligibleChannelRelease,
    normalizeCanaryPercent,
    parseReleaseTagList,
    selectNightlyRelease,
    selectReleaseForRollout,
} from '@releaseSelection/releaseRolloutPolicy';
export type { IReleaseRolloutPolicy, IRolloutRelease } from '@releaseSelection/releaseRolloutPolicy';
