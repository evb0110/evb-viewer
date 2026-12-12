import { app, systemPreferences } from 'electron';
import { EventEmitter } from 'node:events';
import { accessSync, constants } from 'node:fs';
import { resolve } from 'node:path';
import { clamp } from 'es-toolkit/math';
import type { ProgressInfo, UpdateDownloadedEvent, UpdateInfo } from 'electron-updater';
import {
    UPDATES_PLATFORM_FEATURE,
    type IAppUpdateStatus,
    type TAppUpdateCheckOrigin,
    type TAppUpdateReason,
} from '@contracts/updatesPlatformFeature';
import { config } from '@electron/config';
import { runtimeConfig } from '@electron/runtimeConfig';
import { loadSettings, updateSettings } from '@electron/settings';
import { isAbortError } from '@electron/utils/abort';
import { createLogger } from '@electron/utils/createLogger';
import { createIpcProgressPump } from '@electron/utils/createIpcProgressPump';
import { getErrorMessage } from '@electron/utils/error';
import { redactLogText } from '@contracts/redactLogText';
import { waitForBoundedOperation } from '@node-runtime/waitForBoundedOperation';
import { isExpectedUpdateNetworkError } from '@electron/utils/isExpectedUpdateNetworkError';
import { compareVersions, normalizeVersion } from '@electron/updates/versionCompare';
import {
    getSuppressedUpdateVersion,
    markUpdateInstallPending,
    recordPendingUpdateStartup,
    UPDATE_STARTUP_FAILURE_THRESHOLD,
} from '@electron/updateHealthMarker';
import { runDetached } from '@electron/utils/runDetached';
import { resolveApplicationVersion } from '@electron/appVersion';
import { fetchLatestReleaseMetadataVersion } from '@electron/updates/fetchLatestReleaseMetadataVersion';

type TElectronUpdaterModule = typeof import('electron-updater') & {
    default?: Partial<typeof import('electron-updater')>;
};

interface IUpdaterFeedOptions {
    provider: 'generic';
    url: string;
    channel?: string;
    useMultipleRangeRequest?: boolean;
}

interface IUpdaterDownloadToken {
    readonly cancelled: boolean;
    cancel(): void;
    dispose(): void;
    download(): Promise<unknown>;
}

interface IAppAutoUpdater {
    autoDownload: boolean;
    autoInstallOnAppQuit: boolean;
    setFeedURL(options: IUpdaterFeedOptions): void;
    checkForUpdates(): Promise<unknown>;
    quitAndInstall(isSilent?: boolean, isForceRunAfter?: boolean): void;
    on(event: 'update-available', listener: (info: UpdateInfo) => void): unknown;
    on(event: 'download-progress', listener: (progress: ProgressInfo) => void): unknown;
    on(event: 'update-not-available', listener: (info: UpdateInfo) => void): unknown;
    on(event: 'error', listener: (error: unknown) => void): unknown;
    on(event: 'update-downloaded', listener: (event: UpdateDownloadedEvent) => void): unknown;
    removeListener(event: 'update-available', listener: (info: UpdateInfo) => void): unknown;
    removeListener(event: 'download-progress', listener: (progress: ProgressInfo) => void): unknown;
    removeListener(event: 'update-not-available', listener: (info: UpdateInfo) => void): unknown;
    removeListener(event: 'error', listener: (error: unknown) => void): unknown;
    removeListener(event: 'update-downloaded', listener: (event: UpdateDownloadedEvent) => void): unknown;
}

interface ILoadedUpdaterRuntime {
    readonly autoUpdater: IAppAutoUpdater;
    createDownloadToken(): IUpdaterDownloadToken;
}

let electronUpdaterModulePromise: Promise<TElectronUpdaterModule> | null = null;
let loadedUpdaterRuntime: ILoadedUpdaterRuntime | null = null;

const logger = createLogger('updates');
const METADATA_REQUEST_TIMEOUT_MS = 10_000;
const INSTALL_REVERIFY_TIMEOUT_MS = 3_000;
const MIN_POLL_INTERVAL_MS = 60_000;
const MAX_JITTER_RATIO = 0.12;
const UPDATE_PROGRESS_BROADCAST_THROTTLE_MS = 250;
const UPDATER_SHUTDOWN_WAIT_TIMEOUT_MS = 3_000;
const STALE_OFFER_REFRESH_MS = 5 * 60_000;
const GITHUB_RELEASE_OWNER = 'evb0110';
const GITHUB_RELEASE_REPOSITORY = 'evb-viewer';
const GITHUB_RELEASE_DOWNLOAD_BASE_URL = `https://github.com/${GITHUB_RELEASE_OWNER}/${GITHUB_RELEASE_REPOSITORY}/releases/download`;
let resolvedReleaseFeedBaseUrl = GITHUB_RELEASE_DOWNLOAD_BASE_URL;
let configuredUpdaterFeedUrl: string | null = null;

interface IUpdaterCheckDecision {
    shouldCheck: boolean;
    targetVersion: string | null;
    errorMessage?: string;
    errorReason?: TAppUpdateReason;
}

const defaultStatus: IAppUpdateStatus = {
    phase: 'idle',
    origin: 'auto',
    version: null,
    percent: null,
    message: null,
};

let status: IAppUpdateStatus = { ...defaultStatus };
// Each window gets its own copy of the status, built from its webContents id.
export type TUpdateStatusBroadcast = (status: IAppUpdateStatus) => void;
export interface IUpdateRequester {
    senderId: number;
}
let emitStatus: TUpdateStatusBroadcast = () => {};
// Requesters belong to the operation, including its asynchronous install callback.
let operationRequesters: Set<number> | null = null;
let statusRequesters: Set<number> | null = null;
// A startup outcome (failed or applied install) waits for the first window that asks.
let pendingStartupReport: IAppUpdateStatus | null = null;
let initialized = false;
let pollTimer: ReturnType<typeof setTimeout> | null = null;
let currentCheckPromise: Promise<void> | null = null;
let currentDownloadPromise: Promise<void> | null = null;
let currentDownloadCancel: (() => void) | null = null;
let currentCheckOrigin: TAppUpdateCheckOrigin = 'auto';
let installInFlight = false;
let isShuttingDown = false;
let downloadedVersion: string | null = null;
let pendingVersion: string | null = null;
let lastCheckCompletedAt: number | null = null;
let codeSignatureCheckPromise: Promise<boolean> | null = null;
let codeSignatureValid: boolean | null = null;
let listenersRegistered = false;
// Download progress reaches windows at most once per throttle window; other phases pass straight through.
const progressPump = createIpcProgressPump<IAppUpdateStatus>({
    channel: UPDATES_PLATFORM_FEATURE.eventChannels.onStatus,
    getTarget: () => ({ send: (_channel, next) => emitStatus(next) }),
    getKey: () => 'update',
    isTerminal: (next) => next.phase !== 'downloading',
    intervalMs: UPDATE_PROGRESS_BROADCAST_THROTTLE_MS,
    replayMode: { kind: 'external', getReplayPayloads: () => [] },
});
const autoUpdaterListenerUnsubscribe: Array<() => void> = [];
// `onHeld` runs when the quit is held to keep open work, so the install never starts.
type TUpdateInstallShutdownRequester = (install: () => Promise<void>, onHeld: () => void) => void;
function runUpdateInstallImmediately(install: () => Promise<void>) {
    // No coordinator is wired up, so nothing awaits the install; its failure has
    // to be reported here or it becomes an unhandled rejection.
    void install().catch((error) => {
        logger.error(
            'Update installation action failed',
            {
                code: 'MAIN_UPDATE_INSTALL_FAILED',
                cause: error,
            },
            { error: getErrorMessage(error) },
        );
    });
}

let requestUpdateInstallShutdown: TUpdateInstallShutdownRequester = runUpdateInstallImmediately;
function logUpdateCheckFailure(error: unknown, origin: TAppUpdateCheckOrigin) {
    const message = `Update check failed: ${getErrorMessage(error)}`;
    if (origin === 'auto' || isExpectedUpdateNetworkError(error)) {
        logger.warn(message);
        return;
    }
    logger.error(message, {
        code: 'MAIN_UPDATE_CHECK_FAILED',
        cause: error,
    });
}

export function configureUpdateInstallShutdown(requester: TUpdateInstallShutdownRequester | null) {
    requestUpdateInstallShutdown = requester ?? runUpdateInstallImmediately;
}

function getCurrentVersion() {
    return normalizeVersion(resolveApplicationVersion(app)) || null;
}

export function projectUpdateStatusForWindow(snapshot: IAppUpdateStatus, senderId: number): IAppUpdateStatus {
    return {
        ...snapshot,
        requestedHere: statusRequesters?.has(senderId) === true,
    };
}

function updateStatus(next: Partial<IAppUpdateStatus>, requesters = operationRequesters) {
    statusRequesters = requesters;
    const previousPercent = status.percent;
    const message =
        next.message === undefined ? status.message : typeof next.message === 'string' ? redactLogText(next.message) : next.message;
    // Byte counts describe only the progress event that carried them.
    const { bytes: _previousBytes, ...previous } = status;
    status = {
        ...previous,
        ...next,
        message,
        reason: next.reason ?? (next.message === undefined ? status.reason : undefined),
    };
    // The first measured progress, 0% and 100% go out at once and open a new throttle window.
    if ((previousPercent === null && status.percent !== null) || status.percent === 0 || status.percent === 100) {
        progressPump.clear();
    }
    progressPump.enqueue(status);
}

function setIdleStatus(origin: TAppUpdateCheckOrigin, version: string | null = getCurrentVersion()) {
    updateStatus({
        phase: 'idle',
        origin,
        version,
        percent: null,
        message: null,
    });
}

// Unpackaged automation-only loopback update feed seam for Electron E2E tests.
// Packaged builds always ignore this env var and use production feeds only.
function resolveAutomationUpdateFeedBaseUrl(): string | null {
    if (app.isPackaged || !runtimeConfig.automationRendererHooksEnabled) {
        return null;
    }
    const raw = runtimeConfig.test.e2eUpdateFeedUrl;
    if (!raw) {
        return null;
    }
    try {
        const parsed = new URL(raw);
        if (parsed.protocol !== 'http:' || (parsed.hostname !== '127.0.0.1' && parsed.hostname !== 'localhost')) {
            return null;
        }
        return `${parsed.origin}${parsed.pathname}`.replace(/\/+$/u, '');
    } catch {
        return null;
    }
}

function resolveMetadataUrl() {
    const automationFeedBaseUrl = resolveAutomationUpdateFeedBaseUrl();
    return automationFeedBaseUrl ? `${automationFeedBaseUrl}/latest` : config.updates.metadataUrl;
}

// Store builds use Store updates. Standalone Windows installers have separate
// architecture feeds; electron-updater verifies publisher signatures when configured.
function isUpdaterRuntimeSupported() {
    if (resolveAutomationUpdateFeedBaseUrl() !== null) {
        return true;
    }
    return (
        app.isPackaged &&
        process.windowsStore !== true &&
        ((process.platform === 'darwin' && process.arch === 'arm64') ||
            (process.platform === 'win32' && (process.arch === 'x64' || process.arch === 'arm64')))
    );
}

// A failure while fetching an offered update leaves the offer in place, so
// the user can retry it; only a release without an updater feed cannot be.
function toDownloadFailureReason(reason: TAppUpdateReason): TAppUpdateReason {
    return reason === 'feed-unavailable' ? reason : 'download-failed';
}

function getUpdateFailureReason(error: unknown, operation: 'check' | 'download' | 'install'): TAppUpdateReason {
    const cause = error instanceof Error && error.cause ? error.cause : error;
    if (
        operation === 'install' &&
        process.platform === 'darwin' &&
        cause instanceof Error &&
        'code' in cause &&
        (cause.code === 'EACCES' || cause.code === 'EPERM' || cause.code === 'EROFS')
    ) {
        return 'install-permission-denied';
    }
    if (isAbortError(cause) || (cause instanceof Error && cause.name === 'TimeoutError')) {
        return operation === 'check' ? 'check-timed-out' : `${operation}-failed`;
    }
    return isExpectedUpdateNetworkError(cause) ? 'network-unavailable' : `${operation}-failed`;
}

async function ensureUpdaterSupported() {
    if (resolveAutomationUpdateFeedBaseUrl() !== null) {
        return true;
    }
    if (!isUpdaterRuntimeSupported()) {
        return false;
    }
    if (process.platform !== 'darwin') {
        return true;
    }
    if (codeSignatureValid !== null) {
        return codeSignatureValid;
    }

    codeSignatureCheckPromise ??= import('@electron/updates/checkMacCodeSignature')
        .then(({ checkMacCodeSignature }) => checkMacCodeSignature())
        .then((valid) => {
            if (valid !== null) {
                codeSignatureValid = valid;
            }
            if (valid === false) {
                logger.info('Ad-hoc code signature detected; auto-updates require Developer ID signing');
                if (pollTimer) {
                    clearTimeout(pollTimer);
                    pollTimer = null;
                }
            } else if (valid === null) {
                logger.info('Unable to validate macOS code signature; will retry updater support check');
            }
            return valid === true;
        })
        .catch(() => {
            logger.info('Unable to validate macOS code signature; will retry updater support check');
            return false;
        })
        .finally(() => {
            codeSignatureCheckPromise = null;
        });

    return codeSignatureCheckPromise;
}

async function readSkippedVersion() {
    const settings = await loadSettings();
    return normalizeVersion(settings.skippedUpdateVersion) || null;
}

async function writeSkippedVersion(version: string | null) {
    const normalized = normalizeVersion(version);
    await updateSettings((settings) => {
        if (normalized) {
            settings.skippedUpdateVersion = normalized;
        } else {
            delete settings.skippedUpdateVersion;
        }
        return undefined;
    });
}

function getUpdaterMetadataAssetName() {
    if (process.platform === 'win32') {
        return `latest-win-${process.arch}.yml`;
    }
    if (process.platform === 'darwin') {
        return 'latest-mac.yml';
    }
    if (resolveAutomationUpdateFeedBaseUrl() !== null) {
        return 'latest-linux.yml';
    }
    return null;
}

function getReleaseTag(version: string) {
    return version.startsWith('v') ? version : `v${version}`;
}

function getUpdaterReleaseFeedUrl(version: string, baseUrl = resolvedReleaseFeedBaseUrl) {
    return `${baseUrl}/${encodeURIComponent(getReleaseTag(version))}`;
}

function configureUpdaterFeed(autoUpdater: IAppAutoUpdater, targetVersion: string) {
    const url = getUpdaterReleaseFeedUrl(targetVersion);
    configuredUpdaterFeedUrl = url;
    autoUpdater.setFeedURL({
        provider: 'generic',
        url,
        ...(process.platform === 'win32' ? { channel: `latest-win-${process.arch}` } : {}),
        // GitHub release downloads redirect through S3, whose responses do
        // not support electron-updater's multi-range request format.
        useMultipleRangeRequest: false,
    });
}

function remainingDeadlineMs(deadlineMs: number | undefined, fallbackMs: number) {
    if (deadlineMs === undefined) {
        return fallbackMs;
    }
    const remaining = deadlineMs - performance.now();
    if (remaining <= 0) {
        throw new DOMException('Install rollout verification timed out', 'TimeoutError');
    }
    return Math.ceil(remaining);
}

async function hasUpdaterMetadataForVersion(version: string, deadlineMs?: number) {
    const assetName = getUpdaterMetadataAssetName();
    if (!assetName) {
        return false;
    }

    const automationFeedBaseUrl = resolveAutomationUpdateFeedBaseUrl();
    const candidateBaseUrls = automationFeedBaseUrl
        ? [automationFeedBaseUrl]
        : [GITHUB_RELEASE_DOWNLOAD_BASE_URL, config.updates.mirrorReleaseBaseUrl];
    const errors: Array<{
        baseUrl: string;
        error: unknown;
    }> = [];
    for (const baseUrl of candidateBaseUrls) {
        try {
            const url = `${getUpdaterReleaseFeedUrl(version, baseUrl)}/${assetName}`;
            const response = await fetch(url, {
                method: 'HEAD',
                signal: AbortSignal.timeout(remainingDeadlineMs(deadlineMs, METADATA_REQUEST_TIMEOUT_MS)),
            });
            if (response.status === 404) {
                continue;
            }
            if (!response.ok) {
                throw new Error(`Updater metadata probe responded with ${response.status}`);
            }
            resolvedReleaseFeedBaseUrl = baseUrl;
            return true;
        } catch (error) {
            errors.push({
                baseUrl,
                error,
            });
        }
    }
    if (errors.length > 0) {
        throw new Error(
            `Updater feed verification was inconclusive (${errors
                .map(({ baseUrl, error }) => `${baseUrl}: ${getErrorMessage(error)}`)
                .join('; ')})`,
            { cause: errors[0]?.error },
        );
    }
    return false;
}

function validateDownloadedUpdateForInstall(version: string) {
    const currentVersion = getCurrentVersion();
    if (!currentVersion || compareVersions(version, currentVersion) <= 0) {
        throw new Error(`Downloaded update ${version} is not newer than the running version ${currentVersion ?? 'unknown'}`);
    }
}

function clearDownloadedCandidate(version: string) {
    if (downloadedVersion === version) {
        downloadedVersion = null;
    }
    if (pendingVersion === version) {
        pendingVersion = null;
        lastCheckCompletedAt = null;
    }
}

function discardDownloadedCandidateIfNotNewer(context: string) {
    if (!downloadedVersion) {
        return false;
    }
    const currentVersion = getCurrentVersion();
    if (!currentVersion || compareVersions(downloadedVersion, currentVersion) > 0) {
        return false;
    }

    const invalidVersion = downloadedVersion;
    clearDownloadedCandidate(invalidVersion);
    logger.warn('Discarding downloaded update', { invalidVersion, context, currentVersion });
    return true;
}

async function maybeClearSupersededDownloadedVersion(timeoutMs?: number) {
    const candidateVersion = downloadedVersion;
    if (!candidateVersion) {
        return false;
    }
    const deadlineMs = timeoutMs === undefined ? undefined : performance.now() + timeoutMs;

    try {
        const latestVersion = await fetchLatestReleaseMetadataVersion(
            resolveMetadataUrl(),
            logger,
            deadlineMs === undefined ? undefined : { timeoutMs: remainingDeadlineMs(deadlineMs, timeoutMs!) },
        );
        if (downloadedVersion !== candidateVersion) {
            return false;
        }
        const comparison = compareVersions(latestVersion, candidateVersion);
        if (comparison < 0) {
            const currentVersion = getCurrentVersion();
            logger.warn('Discarding cached downloaded update because release metadata rolled back', {
                downloadedVersion: candidateVersion,
                latestVersion,
            });
            downloadedVersion = null;
            pendingVersion = currentVersion && compareVersions(latestVersion, currentVersion) > 0 ? latestVersion : null;
            lastCheckCompletedAt = null;
            return true;
        }

        if (comparison === 0) {
            if (!(await hasUpdaterMetadataForVersion(candidateVersion, deadlineMs))) {
                if (downloadedVersion !== candidateVersion) {
                    return false;
                }
                logger.warn('Discarding cached downloaded update because its updater feed is unavailable', {
                    downloadedVersion: candidateVersion,
                });
                downloadedVersion = null;
                pendingVersion = null;
                lastCheckCompletedAt = null;
                return true;
            }
            return false;
        }

        if (!(await hasUpdaterMetadataForVersion(latestVersion, deadlineMs))) {
            logger.info('Keeping cached downloaded update because the newer release has no updater feed', {
                downloadedVersion: candidateVersion,
                latestVersion,
                assetName: getUpdaterMetadataAssetName() ?? '<unsupported platform>',
            });
            return false;
        }

        if (downloadedVersion !== candidateVersion) {
            return false;
        }
        logger.info('Discarding cached downloaded update in favor of newer metadata release', {
            downloadedVersion: candidateVersion,
            latestVersion,
        });
        downloadedVersion = null;
        pendingVersion = latestVersion;
        lastCheckCompletedAt = null;
        return true;
    } catch (error) {
        logger.warn('Unable to verify whether downloaded update is current', {
            downloadedVersion: downloadedVersion ?? '<unknown>',
            error: getErrorMessage(error),
        });
        return false;
    }
}

function scheduleNextPoll() {
    if (isShuttingDown || codeSignatureValid === false) {
        return;
    }
    if (!isUpdaterRuntimeSupported()) {
        return;
    }

    if (pollTimer) {
        clearTimeout(pollTimer);
        pollTimer = null;
    }

    const baseInterval = clamp(config.updates.pollIntervalMs, MIN_POLL_INTERVAL_MS, Number.POSITIVE_INFINITY);
    const jitter = Math.round(baseInterval * (Math.random() * 2 * MAX_JITTER_RATIO - MAX_JITTER_RATIO));
    const delay = clamp(baseInterval + jitter, MIN_POLL_INTERVAL_MS, Number.POSITIVE_INFINITY);

    pollTimer = schedulePollTimer(delay, 'Automatic update poll failed');
}

function schedulePollTimer(delayMs: number, failureLogPrefix: string) {
    return setTimeout(() => {
        if (isShuttingDown) {
            return;
        }
        void checkForUpdates('auto')
            .catch((error) => {
                logger.warn('Automatic update check failed', { context: failureLogPrefix, error: getErrorMessage(error) });
            })
            .finally(() => {
                if (!isShuttingDown) {
                    scheduleNextPoll();
                }
            });
    }, delayMs);
}

function createAutomationLoopbackUpdaterModule() {
    class LoopbackCancellationToken extends EventEmitter {
        cancelled = false;

        cancel() {
            if (!this.cancelled) {
                this.cancelled = true;
                this.emit('cancel');
            }
        }

        dispose() {
            this.removeAllListeners();
        }
    }

    let feedUrl = '';
    let offeredVersion: string | null = null;
    let offeredArtifactPath: string | null = null;
    let offeredArtifactSize = 0;

    const emitter = new EventEmitter();
    const loopbackUpdater = Object.assign(emitter, {
        autoDownload: false,
        autoInstallOnAppQuit: false,
        setFeedURL(options: string | { url?: string }) {
            feedUrl = (typeof options === 'string' ? options : (options.url ?? '')).replace(/\/+$/u, '');
        },
        async checkForUpdates() {
            const assetName = getUpdaterMetadataAssetName() ?? 'latest-linux.yml';
            const response = await fetch(`${feedUrl}/${assetName}`, {
                signal: AbortSignal.timeout(METADATA_REQUEST_TIMEOUT_MS),
            });
            if (!response.ok) {
                throw new Error(`Loopback updater feed responded with ${response.status}`);
            }
            const yaml = await response.text();
            const versionMatch = /^version:\s*["']?([^\s"']+)["']?/mu.exec(yaml);
            const pathMatch = /^path:\s*["']?([^\s"']+)["']?/mu.exec(yaml);
            const sizeMatch = /^size:\s*(\d+)/mu.exec(yaml);
            const version = normalizeVersion(versionMatch?.[1]) || pendingVersion || '';
            offeredVersion = version || null;
            offeredArtifactPath = pathMatch?.[1] ?? null;
            offeredArtifactSize = sizeMatch ? Number(sizeMatch[1]) : 0;
            const current = getCurrentVersion();
            if (version && (!current || compareVersions(version, current) > 0)) {
                emitter.emit('update-available', { version } as UpdateInfo);
            } else {
                emitter.emit('update-not-available', { version: current ?? version } as UpdateInfo);
            }
            return null;
        },
        async downloadUpdate(cancellationToken?: LoopbackCancellationToken) {
            if (!feedUrl || !offeredArtifactPath || !offeredVersion) {
                throw new Error('No loopback update artifact is available to download');
            }
            const controller = new AbortController();
            const onCancel = () => controller.abort();
            cancellationToken?.once('cancel', onCancel);
            try {
                const response = await fetch(`${feedUrl}/${offeredArtifactPath.replace(/^\/+/u, '')}`, {
                    signal: controller.signal,
                });
                if (!response.ok) {
                    throw new Error(`Loopback update artifact responded with ${response.status}`);
                }
                if (!response.body) {
                    throw new Error('Loopback update artifact returned an empty body');
                }
                const headerLength = Number(response.headers.get('content-length') ?? '0');
                const total = Number.isFinite(headerLength) && headerLength > 0 ? headerLength : offeredArtifactSize;
                const reader = response.body.getReader();
                let transferred = 0;
                for (;;) {
                    const { done, value } = await reader.read();
                    if (done) {
                        break;
                    }
                    transferred += value.byteLength;
                    const percent = total > 0 ? clamp((transferred / total) * 100, 0, 100) : 0;
                    emitter.emit('download-progress', {
                        bytesPerSecond: 0,
                        delta: value.byteLength,
                        percent,
                        total,
                        transferred,
                    } as ProgressInfo);
                }
                if (total > 0 && transferred < total) {
                    throw new Error(`Loopback update download truncated (${transferred}/${total} bytes)`);
                }
                emitter.emit('update-downloaded', { version: offeredVersion } as UpdateDownloadedEvent);
                return [];
            } finally {
                cancellationToken?.removeListener('cancel', onCancel);
            }
        },
        quitAndInstall(_isSilent?: boolean, _isForceRunAfter?: boolean) {
            // Unpackaged automation never overwrites the running Electron binary.
        },
    });

    return {
        autoUpdater: loopbackUpdater,
        createDownloadToken(): IUpdaterDownloadToken {
            const token = new LoopbackCancellationToken();
            return {
                get cancelled() {
                    return token.cancelled;
                },
                cancel() {
                    token.cancel();
                },
                dispose() {
                    token.dispose();
                },
                download() {
                    return loopbackUpdater.downloadUpdate(token);
                },
            };
        },
    } satisfies ILoadedUpdaterRuntime;
}

async function loadElectronUpdaterModule(): Promise<ILoadedUpdaterRuntime> {
    if (loadedUpdaterRuntime) {
        return loadedUpdaterRuntime;
    }
    if (resolveAutomationUpdateFeedBaseUrl() !== null) {
        loadedUpdaterRuntime = createAutomationLoopbackUpdaterModule();
        return loadedUpdaterRuntime;
    }
    electronUpdaterModulePromise ??= import('electron-updater').catch((error) => {
        electronUpdaterModulePromise = null;
        throw error;
    });
    const module = (await electronUpdaterModulePromise) as TElectronUpdaterModule;
    const autoUpdater = module.default?.autoUpdater ?? module.autoUpdater;
    const CancellationTokenCtor = module.CancellationToken ?? module.default?.CancellationToken ?? module.CancellationToken;
    loadedUpdaterRuntime = {
        autoUpdater,
        createDownloadToken(): IUpdaterDownloadToken {
            const token = new CancellationTokenCtor();
            return {
                get cancelled() {
                    return token.cancelled;
                },
                cancel() {
                    token.cancel();
                },
                dispose() {
                    token.dispose();
                },
                download() {
                    return autoUpdater.downloadUpdate(token);
                },
            };
        },
    };
    return loadedUpdaterRuntime;
}

async function ensureAutoUpdaterReady() {
    const loaded = await loadElectronUpdaterModule();
    if (!isShuttingDown) {
        setAutoUpdaterListeners(loaded.autoUpdater);
    }
    return loaded;
}

function setAutoUpdaterListeners(autoUpdater: IAppAutoUpdater) {
    if (listenersRegistered || isShuttingDown) {
        return;
    }
    listenersRegistered = true;
    // Configure both Squirrel processes before the native updater creates its feed.
    if (app.isPackaged && process.platform === 'darwin') {
        systemPreferences.setUserDefault('SquirrelMacEnableDirectContentsWrite', 'boolean', true);
    }
    autoUpdater.autoDownload = false;
    autoUpdater.autoInstallOnAppQuit = false;

    const onUpdateAvailable = (info: UpdateInfo) => {
        const version = normalizeVersion(info.version) || pendingVersion;
        pendingVersion = version;
        if (currentDownloadPromise) {
            return;
        }
        updateStatus({
            phase: 'available',
            origin: currentCheckOrigin,
            version,
            percent: null,
            message: null,
        });
    };
    autoUpdater.on('update-available', onUpdateAvailable);
    autoUpdaterListenerUnsubscribe.push(() => {
        autoUpdater.removeListener('update-available', onUpdateAvailable);
    });

    const onDownloadProgress = (progress: ProgressInfo) => {
        if (!currentDownloadPromise) {
            return;
        }
        updateStatus({
            phase: 'downloading',
            origin: currentCheckOrigin,
            version: pendingVersion,
            percent: progress.percent,
            ...(progress.total > 0
                ? { bytes: { transferred: clamp(progress.transferred, 0, progress.total), total: progress.total } }
                : {}),
            message: null,
        });
    };
    autoUpdater.on('download-progress', onDownloadProgress);
    autoUpdaterListenerUnsubscribe.push(() => {
        autoUpdater.removeListener('download-progress', onDownloadProgress);
    });

    const onUpdateNotAvailable = (info: UpdateInfo) => {
        pendingVersion = null;
        lastCheckCompletedAt = null;
        if (currentCheckOrigin !== 'manual') {
            setIdleStatus('auto', normalizeVersion(info.version) || getCurrentVersion());
            return;
        }

        updateStatus({
            phase: 'no-update',
            origin: 'manual',
            version: normalizeVersion(info.version) || getCurrentVersion(),
            percent: null,
            message: null,
        });
    };
    autoUpdater.on('update-not-available', onUpdateNotAvailable);
    autoUpdaterListenerUnsubscribe.push(() => {
        autoUpdater.removeListener('update-not-available', onUpdateNotAvailable);
    });

    const onUpdaterError = (error: unknown) => {
        // electron-updater emits then rejects. The operation's catch owns its
        // terminal result; the event handles only failures outside those promises.
        if (currentCheckPromise || currentDownloadPromise) {
            return;
        }
        logUpdateCheckFailure(error, currentCheckOrigin);
        const version = downloadedVersion;
        if (!version) {
            return;
        }
        clearDownloadedCandidate(version);
        updateStatus(
            {
                phase: 'error',
                reason: getUpdateFailureReason(error, 'install'),
                origin: 'manual',
                version,
                percent: null,
                message: getErrorMessage(error),
            },
            statusRequesters,
        );
    };
    autoUpdater.on('error', onUpdaterError);
    autoUpdaterListenerUnsubscribe.push(() => {
        autoUpdater.removeListener('error', onUpdaterError);
    });

    const onUpdateDownloaded = (event: UpdateDownloadedEvent) => {
        downloadedVersion = normalizeVersion(event.version) || pendingVersion;
    };
    autoUpdater.on('update-downloaded', onUpdateDownloaded);
    autoUpdaterListenerUnsubscribe.push(() => {
        autoUpdater.removeListener('update-downloaded', onUpdateDownloaded);
    });
}

async function finishDownloadedUpdate(requesters: Set<number> | null, completionOrigin: TAppUpdateCheckOrigin = currentCheckOrigin) {
    if (isShuttingDown) {
        return;
    }
    const version = downloadedVersion;
    if (!version) {
        return;
    }
    try {
        if (discardDownloadedCandidateIfNotNewer('download event')) {
            updateStatus(
                {
                    phase: currentCheckOrigin === 'manual' ? 'no-update' : 'idle',
                    origin: currentCheckOrigin,
                    version: getCurrentVersion(),
                    percent: null,
                    message: null,
                },
                requesters,
            );
            return;
        }

        const skippedVersion = await readSkippedVersion();
        if (isShuttingDown) {
            return;
        }
        if (currentCheckOrigin === 'auto' && skippedVersion && skippedVersion === version) {
            logger.info('Downloaded update skipped for automatic prompts', { version });
            updateStatus(
                {
                    phase: 'idle',
                    origin: 'auto',
                    version,
                    percent: null,
                    message: null,
                },
                requesters,
            );
            return;
        }

        updateStatus(
            {
                phase: 'downloaded',
                origin: completionOrigin,
                version,
                percent: 100,
                message: null,
            },
            requesters,
        );
    } catch (error) {
        const message = `Update install preparation failed: ${getErrorMessage(error)}`;
        logger.error(message, {
            code: 'MAIN_UPDATE_INSTALL_PREPARATION_FAILED',
            cause: error,
        });
        updateStatus(
            {
                phase: 'error',
                reason: 'install-preparation-failed',
                origin: currentCheckOrigin,
                version: pendingVersion,
                percent: null,
                message,
            },
            requesters,
        );
    }
}

async function resolveUpdaterCheckDecision(): Promise<IUpdaterCheckDecision> {
    const currentVersion = normalizeVersion(resolveApplicationVersion(app));
    let latestVersion: string;
    resolvedReleaseFeedBaseUrl = GITHUB_RELEASE_DOWNLOAD_BASE_URL;

    try {
        latestVersion = await fetchLatestReleaseMetadataVersion(resolveMetadataUrl(), logger);
    } catch (error) {
        const message = isAbortError(error) ? 'Timed out while checking for updates.' : `Update check failed: ${getErrorMessage(error)}`;
        logger.warn('Unable to query update metadata', { error: message });
        return {
            shouldCheck: false,
            targetVersion: null,
            errorMessage: message,
            errorReason: getUpdateFailureReason(error, 'check'),
        };
    }

    if (compareVersions(latestVersion, currentVersion) <= 0) {
        pendingVersion = null;
        return {
            shouldCheck: false,
            targetVersion: null,
        };
    }

    const suppressedVersion = await getSuppressedUpdateVersion(currentVersion);
    if (suppressedVersion === latestVersion) {
        logger.info('Suppressing update after repeated startup failures; install a newer candidate or update manually', { latestVersion });
        pendingVersion = null;
        return {
            shouldCheck: false,
            targetVersion: null,
        };
    }

    try {
        if (!(await hasUpdaterMetadataForVersion(latestVersion))) {
            logger.info('Skipping in-app updater check because the release has no updater feed', {
                latestVersion,
                assetName: getUpdaterMetadataAssetName() ?? '<unsupported platform>',
            });
            pendingVersion = null;
            return {
                shouldCheck: false,
                targetVersion: latestVersion,
                errorReason: 'feed-unavailable',
                errorMessage: `Update ${latestVersion} is available, but its ${getUpdaterMetadataAssetName() ?? '<unsupported platform>'} feed is not published. Download the release manually.`,
            };
        }
    } catch (error) {
        const message = isAbortError(error)
            ? 'Timed out while checking updater metadata.'
            : `Update feed verification failed: ${getErrorMessage(error)}`;
        logger.warn('Unable to verify updater metadata', { latestVersion, error: message });
        return {
            shouldCheck: false,
            targetVersion: null,
            errorMessage: message,
            errorReason: getUpdateFailureReason(error, 'check'),
        };
    }

    const skippedVersion = await readSkippedVersion();
    if (skippedVersion && compareVersions(latestVersion, skippedVersion) > 0) {
        // Newer release exists; stale skip can be dropped.
        await writeSkippedVersion(null);
    }

    if (skippedVersion && skippedVersion === latestVersion) {
        logger.info('Skipping automatic prompt for ignored version', { latestVersion });
        pendingVersion = null;
        return {
            shouldCheck: false,
            targetVersion: null,
        };
    }

    pendingVersion = latestVersion;
    return {
        shouldCheck: true,
        targetVersion: latestVersion,
    };
}

function setCheckingStatus() {
    updateStatus({
        phase: 'checking',
        origin: 'manual',
        version: pendingVersion,
        percent: null,
        message: null,
    });
}

async function checkForUpdates(origin: TAppUpdateCheckOrigin) {
    // A slow download owns the status; an automatic poll would publish over it.
    if (isShuttingDown || (origin === 'auto' && currentDownloadPromise)) {
        return;
    }
    if (currentCheckPromise) {
        if (origin === 'manual') {
            setCheckingStatus();
            if (currentCheckOrigin === 'auto') {
                await currentCheckPromise;
                return checkForUpdates('manual');
            }
        }
        return currentCheckPromise;
    }
    currentCheckOrigin = origin;
    const requesters = operationRequesters;
    currentCheckPromise = (async () => {
        if (!isUpdaterRuntimeSupported()) {
            if (origin === 'manual') {
                updateStatus({
                    phase: 'unsupported',
                    origin: 'manual',
                    version: getCurrentVersion(),
                    percent: null,
                    message: null,
                    reason: process.windowsStore === true ? 'store-updates' : 'runtime-unsupported',
                });
            }
            return;
        }
        if (origin === 'manual') {
            setCheckingStatus();
        }
        if (!(await ensureUpdaterSupported())) {
            if (origin === 'manual') {
                updateStatus({
                    phase: 'unsupported',
                    origin: 'manual',
                    version: getCurrentVersion(),
                    percent: null,
                    message: 'Updates require a signed packaged build.',
                    reason: 'signed-build-required',
                });
            } else {
                updateStatus({
                    phase: 'unsupported',
                    origin: 'auto',
                    version: getCurrentVersion(),
                    percent: null,
                    message: null,
                });
            }
            return;
        }

        discardDownloadedCandidateIfNotNewer('update check');
        const supersededDownloadedVersion = await maybeClearSupersededDownloadedVersion();
        if (downloadedVersion && !supersededDownloadedVersion) {
            const skippedVersion = await readSkippedVersion();
            if (!(origin === 'auto' && skippedVersion === downloadedVersion)) {
                updateStatus({
                    phase: 'downloaded',
                    origin,
                    version: downloadedVersion,
                    percent: 100,
                    message: null,
                });
            }
            return;
        }

        const decision = await resolveUpdaterCheckDecision();
        if (!decision.shouldCheck) {
            if (decision.errorMessage && origin === 'manual') {
                updateStatus({
                    phase: 'error',
                    reason: decision.errorReason,
                    origin,
                    version: decision.targetVersion ?? pendingVersion ?? getCurrentVersion(),
                    percent: null,
                    message: decision.errorMessage,
                });
                return;
            }
            if (decision.errorMessage) {
                setIdleStatus('auto');
                return;
            }
            if (origin === 'manual') {
                updateStatus({
                    phase: 'no-update',
                    origin: 'manual',
                    version: getCurrentVersion(),
                    percent: null,
                    message: null,
                });
            } else {
                setIdleStatus('auto');
            }
            return;
        }

        // The rollout endpoint owns candidate selection, rather than GitHub latest.
        if (!decision.targetVersion) {
            throw new Error('Update metadata selected no target release.');
        }
        if (isShuttingDown) {
            return;
        }
        const { autoUpdater } = await ensureAutoUpdaterReady();
        if (isShuttingDown) {
            return;
        }
        configureUpdaterFeed(autoUpdater, decision.targetVersion);
        await autoUpdater.checkForUpdates();
        if (isShuttingDown) {
            return;
        }
        lastCheckCompletedAt = pendingVersion ? performance.now() : null;
        await finishDownloadedUpdate(requesters);
    })()
        .catch((error) => {
            logUpdateCheckFailure(error, origin);
            updateStatus(
                {
                    phase: 'error',
                    reason: getUpdateFailureReason(error, 'check'),
                    origin,
                    version: pendingVersion,
                    percent: null,
                    message: `Update check failed: ${getErrorMessage(error)}`,
                },
                requesters,
            );
        })
        .finally(() => {
            currentCheckPromise = null;
        });
    return currentCheckPromise;
}

export function initializeUpdates(broadcast: TUpdateStatusBroadcast) {
    isShuttingDown = false;
    emitStatus = broadcast;
    emitStatus(status);

    if (initialized) {
        return;
    }
    initialized = true;

    const currentVersion = getCurrentVersion();
    if (currentVersion) {
        runDetached(
            async () => {
                const marker = await recordPendingUpdateStartup(currentVersion);
                if (marker && !marker.installationApplied) {
                    const message = `Update installation failed: ${marker.pendingVersion} could not be installed; version ${currentVersion} was relaunched`;
                    logger.error(message, {
                        code: 'MAIN_UPDATE_STARTUP_FAILED',
                        cause: marker,
                    });
                    pendingStartupReport = {
                        phase: 'error',
                        reason: 'install-failed',
                        origin: 'manual',
                        version: marker.pendingVersion,
                        percent: null,
                        message,
                    };
                    updateStatus(pendingStartupReport, new Set());
                } else if (marker && marker.startupAttempts >= UPDATE_STARTUP_FAILURE_THRESHOLD) {
                    logger.error(
                        'Update failed to reach renderer readiness on consecutive startups',
                        {
                            code: 'MAIN_UPDATE_STARTUP_FAILED',
                            cause: marker,
                        },
                        { currentVersion, startupAttempts: marker.startupAttempts },
                    );
                }
            },
            {
                label: 'record pending update startup',
                logger,
            },
        );
    }

    if (!isUpdaterRuntimeSupported()) {
        logger.info('Automatic updates disabled in this runtime');
        updateStatus({
            phase: 'unsupported',
            origin: 'auto',
            version: getCurrentVersion(),
            percent: null,
            message: null,
        });
        return;
    }

    // Defer loading electron-updater and running macOS /usr/bin/codesign
    // verification until the first scheduled or manual update check so startup
    // stays free of heavy updater bundle evaluation and bundle signature scans.
    const initialDelayMs = Math.max(config.updates.initialDelayMs, 1000);
    pollTimer = schedulePollTimer(initialDelayMs, 'Initial automatic update check failed');
}

export async function triggerManualUpdateCheck(requester: IUpdateRequester) {
    if (isShuttingDown) {
        return { started: false };
    }
    if (currentDownloadPromise) {
        if (status.phase === 'downloading') {
            operationRequesters?.add(requester.senderId);
            emitStatus(status);
            return { started: true };
        }
        await currentDownloadPromise;
    }
    const requesters = operationRequesters ?? new Set<number>();
    operationRequesters = requesters;
    requesters.add(requester.senderId);
    try {
        await checkForUpdates('manual');
    } finally {
        if (operationRequesters === requesters && !currentCheckPromise) {
            requesters.clear();
            operationRequesters = null;
        }
    }
    return { started: true };
}

export function getUpdateStatus(requester?: IUpdateRequester) {
    if (requester && pendingStartupReport) {
        const report = pendingStartupReport;
        pendingStartupReport = null;
        return {
            ...report,
            requestedHere: true,
        };
    }
    const snapshot = {
        ...status,
        version: status.version ?? getCurrentVersion(),
    };
    return requester ? projectUpdateStatusForWindow(snapshot, requester.senderId) : snapshot;
}

export function downloadAvailableUpdate(requester: IUpdateRequester) {
    if (isShuttingDown || !pendingVersion || downloadedVersion) {
        return { started: false };
    }

    if (currentDownloadPromise) {
        operationRequesters?.add(requester.senderId);
        emitStatus(status);
        return { started: true };
    }
    const requesters = new Set([requester.senderId]);
    operationRequesters = requesters;
    let candidateVersion = pendingVersion;
    currentCheckOrigin = 'manual';
    // No percentage until bytes arrive: the offer may first be refreshed.
    updateStatus({
        phase: 'downloading',
        origin: 'manual',
        version: candidateVersion,
        percent: null,
        message: null,
    });

    let downloadCancelled = false;
    let downloadCancellationToken: IUpdaterDownloadToken | null = loadedUpdaterRuntime ? loadedUpdaterRuntime.createDownloadToken() : null;
    const cancelDownload = () => {
        downloadCancelled = true;
        downloadCancellationToken?.cancel();
    };
    currentDownloadCancel = cancelDownload;
    currentDownloadPromise = Promise.resolve()
        .then(async () => {
            if (isShuttingDown || downloadCancelled) {
                return false;
            }
            const { autoUpdater, createDownloadToken } = await ensureAutoUpdaterReady();
            if (isShuttingDown || downloadCancelled) {
                return false;
            }
            const feedMismatch = getUpdaterReleaseFeedUrl(candidateVersion) !== configuredUpdaterFeedUrl;
            if (feedMismatch || (lastCheckCompletedAt !== null && performance.now() - lastCheckCompletedAt >= STALE_OFFER_REFRESH_MS)) {
                const decision = await resolveUpdaterCheckDecision();
                if (isShuttingDown || downloadCancelled) {
                    return false;
                }
                if (!decision.shouldCheck) {
                    if (!pendingVersion) {
                        lastCheckCompletedAt = null;
                    }
                    if (decision.errorMessage) {
                        updateStatus(
                            {
                                phase: 'error',
                                reason: toDownloadFailureReason(decision.errorReason ?? 'check-failed'),
                                origin: 'manual',
                                version: decision.targetVersion ?? candidateVersion,
                                percent: null,
                                message: decision.errorMessage,
                            },
                            requesters,
                        );
                        return false;
                    }
                    updateStatus(
                        {
                            phase: 'no-update',
                            origin: 'manual',
                            version: getCurrentVersion(),
                            percent: null,
                            message: null,
                        },
                        requesters,
                    );
                    return false;
                }
                if (
                    decision.targetVersion &&
                    (decision.targetVersion !== candidateVersion ||
                        getUpdaterReleaseFeedUrl(decision.targetVersion) !== configuredUpdaterFeedUrl)
                ) {
                    candidateVersion = decision.targetVersion;
                    pendingVersion = candidateVersion;
                    configureUpdaterFeed(autoUpdater, candidateVersion);
                    await autoUpdater.checkForUpdates();
                    if (isShuttingDown || downloadCancelled) {
                        return false;
                    }
                    lastCheckCompletedAt = pendingVersion ? performance.now() : null;
                    if (downloadedVersion) {
                        return true;
                    }
                    if (!pendingVersion) {
                        return false;
                    }
                    candidateVersion = pendingVersion;
                    updateStatus({
                        phase: 'downloading',
                        origin: 'manual',
                        version: candidateVersion,
                        percent: null,
                        message: null,
                    });
                } else {
                    lastCheckCompletedAt = performance.now();
                }
            }
            downloadCancellationToken ??= createDownloadToken();
            if (isShuttingDown || downloadCancelled) {
                downloadCancellationToken.cancel();
                return false;
            }
            await downloadCancellationToken.download();
            return true;
        })
        .then((downloaded) => {
            if (!downloaded || isShuttingDown || downloadCancelled) {
                return;
            }
            return finishDownloadedUpdate(requesters, 'auto');
        })
        .catch((error) => {
            if (isShuttingDown || downloadCancelled || downloadCancellationToken?.cancelled) {
                return;
            }
            downloadedVersion = null;
            const message = `Update download failed: ${getErrorMessage(error)}`;
            if (isExpectedUpdateNetworkError(error)) {
                logger.warn(message);
            } else {
                logger.error(message, {
                    code: 'MAIN_UPDATE_DOWNLOAD_FAILED',
                    cause: error,
                });
            }
            updateStatus(
                {
                    phase: 'error',
                    reason: toDownloadFailureReason(getUpdateFailureReason(error, 'download')),
                    origin: 'manual',
                    version: candidateVersion,
                    percent: null,
                    message,
                },
                requesters,
            );
        })
        .finally(() => {
            downloadCancellationToken?.dispose();
            if (currentDownloadCancel === cancelDownload) {
                currentDownloadCancel = null;
            }
            currentDownloadPromise = null;
            if (operationRequesters === requesters) {
                operationRequesters = null;
            }
        });

    return { started: true };
}

export async function installDownloadedUpdate(requester: IUpdateRequester) {
    if (isShuttingDown || !downloadedVersion || installInFlight) {
        return { started: false };
    }

    const requesters = new Set([requester.senderId]);
    const candidateVersion = downloadedVersion;

    // Installation is always user-initiated, so errors must surface to the UI
    currentCheckOrigin = 'manual';

    try {
        validateDownloadedUpdateForInstall(candidateVersion);
        if (app.isPackaged && process.platform === 'darwin') {
            accessSync(resolve(process.execPath, '..', '..', '..'), constants.W_OK);
        }
    } catch (error) {
        clearDownloadedCandidate(downloadedVersion);
        const message = `Update installation failed: ${getErrorMessage(error)}`;
        logger.warn(message);
        updateStatus(
            {
                phase: 'error',
                reason: getUpdateFailureReason(error, 'install'),
                origin: 'manual',
                version: candidateVersion,
                percent: null,
                message,
            },
            requesters,
        );
        return { started: false };
    }

    installInFlight = true;
    try {
        // Re-verify rollout eligibility before installing so a canary withdrawn
        // or superseded after download cannot install on a direct Restart click.
        // Network/timeout failures return false and preserve offline installs.
        const superseded = await maybeClearSupersededDownloadedVersion(INSTALL_REVERIFY_TIMEOUT_MS);
        if (isShuttingDown) {
            return { started: false };
        }
        if (superseded) {
            updateStatus(
                {
                    phase: pendingVersion ? 'available' : 'no-update',
                    origin: 'manual',
                    version: pendingVersion ?? getCurrentVersion(),
                    percent: null,
                    message: null,
                },
                requesters,
            );
            return { started: false };
        }
        if (downloadedVersion !== candidateVersion) {
            return { started: false };
        }

        try {
            await writeSkippedVersion(null);
        } catch (error) {
            logger.warn('Failed to clear skipped update version before install', { error: getErrorMessage(error) });
        }
        if (isShuttingDown || downloadedVersion !== candidateVersion) {
            return { started: false };
        }
    } finally {
        installInFlight = false;
    }
    // Windows show the restart as soon as the request passes its checks.
    updateStatus(
        {
            phase: 'installing',
            origin: 'manual',
            version: candidateVersion,
            percent: null,
            message: null,
        },
        requesters,
    );
    const restoreReadyAfterHeldQuit = () => {
        if (downloadedVersion !== candidateVersion || status.phase !== 'installing') {
            return;
        }
        updateStatus(
            {
                phase: 'downloaded',
                reason: 'restart-held',
                origin: 'manual',
                version: candidateVersion,
                percent: 100,
                message: null,
            },
            requesters,
        );
    };
    // The marker is written here rather than before the quit request, because a
    // quit that is held or superseded never reaches this callback. A marker left
    // behind by an install that was never attempted reads on the next launch as
    // a failed install, and three of those suppress the version for a week.
    requestUpdateInstallShutdown(async () => {
        if (downloadedVersion !== candidateVersion) {
            app.quit();
            return;
        }
        try {
            await markUpdateInstallPending(candidateVersion);
        } catch (error) {
            const message = `Update installation aborted: failed to write update health marker: ${getErrorMessage(error)}`;
            logger.error(message, {
                code: 'MAIN_UPDATE_INSTALL_PREPARATION_FAILED',
                cause: error,
            });
            updateStatus(
                {
                    phase: 'error',
                    reason: 'install-preparation-failed',
                    origin: 'manual',
                    version: candidateVersion,
                    percent: null,
                    message,
                },
                requesters,
            );
            // Cleanup has already shut the app's services down; failing here
            // lets the shutdown coordinator finish the quit.
            throw error;
        }
        // Cleanup has already shut updater listeners down; invoke the native
        // installer without re-registering renderer status listeners. On macOS
        // Squirrel fetches the update only now, so a failure arrives later as an
        // event; quitting then lets the next launch report the failed install.
        const { autoUpdater } = await loadElectronUpdaterModule();
        autoUpdater.on('error', (error: unknown) => {
            logger.error('Native update installation failed after cleanup', {
                code: 'MAIN_UPDATE_INSTALL_FAILED',
                cause: error,
            });
            app.quit();
        });
        autoUpdater.quitAndInstall(false, true);
    }, restoreReadyAfterHeldQuit);
    return { started: true };
}

/** Reports, once, that this launch runs an update the app installed. */
export function reportAppliedUpdate(version: string) {
    if (isShuttingDown || status.phase !== 'idle') {
        return;
    }
    pendingStartupReport = {
        phase: 'idle',
        reason: 'update-applied',
        origin: 'auto',
        version,
        percent: null,
        message: null,
    };
    updateStatus(pendingStartupReport, new Set());
}

export function deferDownloadedUpdate() {
    const candidateVersion = downloadedVersion ?? pendingVersion;
    if (!candidateVersion) {
        return;
    }

    updateStatus({
        phase: 'idle',
        origin: 'manual',
        version: candidateVersion,
        percent: null,
        message: null,
    });
}

export async function skipUpdateVersion(version: string) {
    const normalized = normalizeVersion(version);
    if (!normalized) {
        return;
    }

    await writeSkippedVersion(normalized);
    downloadedVersion = null;
    pendingVersion = null;
    lastCheckCompletedAt = null;
    updateStatus({
        phase: 'idle',
        origin: 'manual',
        version: normalized,
        percent: null,
        message: null,
    });
}

export async function shutdownUpdates() {
    isShuttingDown = true;
    if (pollTimer) {
        clearTimeout(pollTimer);
        pollTimer = null;
    }
    progressPump.clear();
    currentDownloadCancel?.();
    currentDownloadCancel = null;

    for (const pending of [currentCheckPromise, currentDownloadPromise]) {
        if (!pending) {
            continue;
        }
        try {
            await waitForBoundedOperation(pending, {
                timeoutMs: UPDATER_SHUTDOWN_WAIT_TIMEOUT_MS,
                timeoutResult: undefined,
                unref: true,
            });
        } catch {
            // The operation owns its failure; shutdown only drains it.
        }
    }

    for (const unsubscribe of autoUpdaterListenerUnsubscribe.splice(0)) {
        try {
            unsubscribe();
        } catch {
            // Ignore listener cleanup failures.
        }
    }
    listenersRegistered = false;
}
