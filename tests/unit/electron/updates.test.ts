// @vitest-environment happy-dom
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { ref, computed } from 'vue';
import { chmodSync, mkdirSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type * as UpdatesOwner from '@electron/updates';
import type { useAppUpdates } from '@app/composables/useAppUpdates';
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import type { IPlatformApi } from '@contracts/platformApi';
import { createShutdownCoordinator } from '@electron/bootstrap/shutdown';

type TMockSettings = Record<string, unknown>;
type TMockSettingsUpdater = (settings: TMockSettings) => Partial<TMockSettings> | undefined | Promise<Partial<TMockSettings> | undefined>;
interface IMockPendingUpdateStartup {
    installationApplied: boolean;
    shouldReportMismatch: boolean;
    installRequestedAt: number;
    pendingVersion: string;
    startupAttempts: number;
    version: 1;
}

// The window that asks for manual checks; the tests read the status pushed to it.
const requester = { senderId: 1 };

const mocks = vi.hoisted(() => {
    class TestCancellationToken {
        cancelled = false;

        cancel() {
            this.cancelled = true;
        }

        dispose() {}
    }

    class TestEmitter {
        private readonly listeners = new Map<string, Set<(...args: unknown[]) => void>>();

        on(event: string, handler: (...args: unknown[]) => void) {
            const handlers = this.listeners.get(event) ?? new Set<(...args: unknown[]) => void>();
            handlers.add(handler);
            this.listeners.set(event, handlers);
            return this;
        }

        emit(event: string, ...args: unknown[]) {
            for (const handler of this.listeners.get(event) ?? []) {
                handler(...args);
            }
            return this;
        }

        removeListener(event: string, handler: (...args: unknown[]) => void) {
            this.listeners.get(event)?.delete(handler);
            return this;
        }

        removeAllListeners() {
            this.listeners.clear();
            return this;
        }
    }

    const autoUpdater = new TestEmitter() as TestEmitter & {
        autoDownload: boolean;
        autoInstallOnAppQuit: boolean;
        checkForUpdates: ReturnType<typeof vi.fn>;
        downloadUpdate: ReturnType<typeof vi.fn>;
        quitAndInstall: ReturnType<typeof vi.fn>;
        setFeedURL: ReturnType<typeof vi.fn>;
    };

    autoUpdater.autoDownload = true;
    autoUpdater.autoInstallOnAppQuit = false;
    autoUpdater.checkForUpdates = vi.fn();
    autoUpdater.downloadUpdate = vi.fn();
    autoUpdater.quitAndInstall = vi.fn();
    autoUpdater.setFeedURL = vi.fn();
    const checkMacCodeSignature = vi.fn(async () => true as boolean | null);
    const sessionCookies = {
        get: vi.fn(async (): Promise<Array<{ value: string }>> => []),
        set: vi.fn(async () => undefined),
    };

    return {
        systemPreferences: { setUserDefault: vi.fn() },
        app: {
            getVersion: vi.fn(() => '1.0.0'),
            isPackaged: true,
            quit: vi.fn(),
        },
        CancellationToken: TestCancellationToken,
        autoUpdater,
        checkMacCodeSignature,
        fetch: vi.fn(),
        session: { defaultSession: { cookies: sessionCookies } },
        loadSettings: vi.fn(async () => ({})),
        markUpdateInstallPending: vi.fn(async () => {}),
        recordPendingUpdateStartup: vi.fn<() => Promise<IMockPendingUpdateStartup | null>>(async () => null),
        logger: {
            error: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
        },
        updateSettings: vi.fn(async (updater: TMockSettingsUpdater) => {
            const settings: TMockSettings = {};
            const patch = await updater(settings);
            return patch && typeof patch === 'object'
                ? {
                      ...settings,
                      ...patch,
                  }
                : settings;
        }),
    };
});

vi.mock('electron', () => ({
    app: mocks.app,
    systemPreferences: mocks.systemPreferences,
    session: mocks.session,
}));

vi.mock('electron-updater', () => ({
    CancellationToken: mocks.CancellationToken,
    default: { autoUpdater: mocks.autoUpdater },
}));

vi.mock('@electron/config', () => ({
    config: {
        updates: {
            initialDelayMs: 1_000,
            metadataUrl: 'https://updates.example.test/latest',
            mirrorMetadataUrl: 'https://mirror.example.test/channels/stable.json',
            mirrorReleaseBaseUrl: 'https://mirror.example.test/releases',
            nightlyMirrorReleaseBaseUrl: 'https://mirror.example.test/nightly/releases',
            pollIntervalMs: 60_000,
        },
    },
}));

vi.mock('@electron/settings', () => ({
    loadSettings: mocks.loadSettings,
    updateSettings: mocks.updateSettings,
}));
vi.mock('@electron/updateHealthMarker', () => ({
    getSuppressedUpdateVersion: vi.fn().mockResolvedValue(null),
    markUpdateInstallPending: mocks.markUpdateInstallPending,
    recordPendingUpdateStartup: mocks.recordPendingUpdateStartup,
    UPDATE_STARTUP_FAILURE_THRESHOLD: 3,
}));
vi.mock('@electron/updates/checkMacCodeSignature', () => ({ checkMacCodeSignature: mocks.checkMacCodeSignature }));

vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => mocks.logger }));

let rendererPlatform: IPlatformApi = createElectronPlatformApiFixture();
vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => rendererPlatform,
    usesSystemUpdateInstaller: () => false,
}));
vi.mock('@app/utils/browserLogger', () => ({
    BrowserLogger: {
        error: vi.fn(),
        diagnostic: vi.fn(),
    },
}));
vi.mock('@app/composables/useTypedI18n', () => ({ useTypedI18n: () => ({ t: (key: string) => key }) }));

const originalPlatform = process.platform;
const originalArch = process.arch;
const originalWindowsStore = process.windowsStore;
const hostExecPath = process.execPath;
let writableBundle: string;

function createMetadataResponse(version: string, setCookie?: string) {
    const headers = new Headers();
    if (setCookie) {
        headers.set('set-cookie', setCookie);
    }
    const body = JSON.stringify({ release: { tag: version } });
    return {
        headers,
        ok: true,
        status: 200,
        body: { getReader: () => new Response(body).body!.getReader() },
        json: async () => ({ release: { tag: version } }),
    };
}

function createEmptyResponse(status = 200) {
    return {
        headers: new Headers(),
        ok: status >= 200 && status < 300,
        status,
        json: async () => ({}),
    };
}

async function flushPromises() {
    await Promise.resolve();
    await Promise.resolve();
}

let testedOwner: typeof UpdatesOwner | undefined;
async function loadUpdatesModule() {
    vi.resetModules();
    testedOwner = await import('@electron/updates');
    return testedOwner;
}

beforeAll(() => {
    writableBundle = mkdtempSync(join(tmpdir(), 'evb-updater-bundle-'));
    mkdirSync(join(writableBundle, 'Contents', 'MacOS'), { recursive: true });
    Object.defineProperty(process, 'platform', {
        configurable: true,
        value: 'darwin',
    });
    Object.defineProperty(process, 'arch', {
        configurable: true,
        value: 'arm64',
    });
    Object.defineProperty(process, 'windowsStore', {
        configurable: true,
        value: false,
    });
});

describe('updates robustness', () => {
    beforeEach(() => {
        Object.defineProperty(process, 'execPath', {
            configurable: true,
            value: join(writableBundle, 'Contents', 'MacOS', 'EVB Viewer'),
        });
        Object.defineProperty(process, 'platform', {
            configurable: true,
            value: 'darwin',
        });
        Object.defineProperty(process, 'arch', {
            configurable: true,
            value: 'arm64',
        });
        Object.defineProperty(process, 'windowsStore', {
            configurable: true,
            value: false,
        });
        vi.useFakeTimers();
        vi.clearAllMocks();
        mocks.autoUpdater.removeAllListeners();
        mocks.autoUpdater.checkForUpdates.mockReset();
        mocks.autoUpdater.downloadUpdate.mockReset();
        mocks.autoUpdater.downloadUpdate.mockResolvedValue([]);
        mocks.autoUpdater.quitAndInstall.mockReset();
        mocks.autoUpdater.setFeedURL.mockReset();
        mocks.checkMacCodeSignature.mockReset();
        mocks.checkMacCodeSignature.mockResolvedValue(true);
        mocks.fetch.mockReset();
        mocks.session.defaultSession.cookies.get.mockReset();
        mocks.session.defaultSession.cookies.set.mockReset();
        mocks.session.defaultSession.cookies.get.mockResolvedValue([]);
        mocks.session.defaultSession.cookies.set.mockResolvedValue(undefined);
        mocks.loadSettings.mockReset();
        mocks.markUpdateInstallPending.mockClear();
        mocks.recordPendingUpdateStartup.mockReset();
        mocks.recordPendingUpdateStartup.mockResolvedValue(null);
        mocks.updateSettings.mockReset();
        mocks.app.getVersion.mockReturnValue('1.0.0');
        mocks.loadSettings.mockResolvedValue({});
        mocks.updateSettings.mockImplementation(async (updater: TMockSettingsUpdater) => {
            const settings: TMockSettings = {};
            const patch = await updater(settings);
            return patch && typeof patch === 'object'
                ? {
                      ...settings,
                      ...patch,
                  }
                : settings;
        });
        vi.stubGlobal('fetch', mocks.fetch);
    });

    afterEach(async () => {
        try {
            await testedOwner?.shutdownUpdates();
        } catch {
            // Ignore reset/import failures during teardown.
        }
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
        vi.useRealTimers();
    });

    async function stageDownloadedUpdate(updates: Awaited<ReturnType<typeof loadUpdatesModule>>, version = '1.1.0') {
        const isNightly = version.includes('-nightly.');
        mocks.fetch.mockImplementation(async (url: string) => {
            if (url === 'https://updates.example.test/latest?channel=nightly') {
                return isNightly ? createMetadataResponse(version) : createEmptyResponse(503);
            }
            if (url === 'https://updates.example.test/latest') {
                return isNightly ? createEmptyResponse(503) : createMetadataResponse(version);
            }
            return createEmptyResponse(200);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () => {
            mocks.autoUpdater.emit('update-downloaded', { version });
        });
        await updates.triggerManualUpdateCheck(requester);
    }

    it.skipIf(originalPlatform === 'win32' || process.getuid?.() === 0)(
        'keeps the app running and explains a non-writable macOS installation before shutdown',
        async () => {
            const root = mkdtempSync(join(tmpdir(), 'evb-update-permission-'));
            const bundle = join(root, 'EVB Viewer.app');
            mkdirSync(join(bundle, 'Contents', 'MacOS'), { recursive: true });
            const originalExecPath = process.execPath;
            Object.defineProperty(process, 'execPath', {
                configurable: true,
                value: join(bundle, 'Contents', 'MacOS', 'EVB Viewer'),
            });
            chmodSync(bundle, 0o555);
            try {
                const updates = await loadUpdatesModule();
                updates.initializeUpdates(() => {});
                await stageDownloadedUpdate(updates, '1.1.0');
                let shutdownRequested = false;
                updates.configureUpdateInstallShutdown(() => {
                    shutdownRequested = true;
                });

                await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
                expect(shutdownRequested).toBe(false);
                expect(mocks.markUpdateInstallPending).not.toHaveBeenCalled();
                expect(updates.getUpdateStatus(requester)).toMatchObject({
                    phase: 'error',
                    reason: 'install-permission-denied',
                    requestedHere: true,
                });
            } finally {
                Object.defineProperty(process, 'execPath', {
                    configurable: true,
                    value: originalExecPath,
                });
                chmodSync(bundle, 0o755);
                rmSync(root, {
                    recursive: true,
                    force: true,
                });
            }
        },
    );

    it('redacts endpoint credentials and URL values from updater status messages', async () => {
        const endpointError = new Error(
            'GET https://user:pass@updates.example.test:8443/latest?channel=stable&token=secret#private failed',
        );
        mocks.fetch.mockRejectedValue(endpointError);
        mocks.autoUpdater.checkForUpdates.mockRejectedValue(endpointError);

        const updates = await loadUpdatesModule();
        const statuses: Array<Record<string, unknown>> = [];
        updates.initializeUpdates((statusFor) => statuses.push({ ...updates.projectUpdateStatusForWindow(statusFor, requester.senderId) }));

        await updates.triggerManualUpdateCheck(requester);

        expect(statuses.at(-1)).toMatchObject({
            phase: 'error',
            message:
                'Update check failed: Release rollout metadata failed (https://updates.example.test/latest: GET https://[redacted]@updates.example.test:8443/latest?channel=[redacted]&token=[redacted]#[redacted] failed)',
        });
    });

    it('reports that an older version started without asserting installation failed', async () => {
        mocks.recordPendingUpdateStartup.mockResolvedValue({
            installationApplied: false,
            shouldReportMismatch: true,
            installRequestedAt: Date.now(),
            pendingVersion: '1.1.0',
            startupAttempts: 1,
            version: 1,
        });

        const updates = await loadUpdatesModule();
        const statuses: Array<Record<string, unknown>> = [];
        updates.initializeUpdates((statusFor) => statuses.push({ ...updates.projectUpdateStatusForWindow(statusFor, requester.senderId) }));
        await flushPromises();

        expect(statuses.at(-1)).toMatchObject({
            message: 'Update to 1.1.0 was requested, but version 1.0.0 started instead. Installation has not been confirmed.',
            reason: 'install-not-confirmed',
            origin: 'manual',
            phase: 'error',
            version: '1.1.0',
        });
        expect(mocks.logger.error).toHaveBeenCalledWith(
            expect.stringContaining('Update to 1.1.0 was requested, but version 1.0.0 started instead.'),
            {
                code: 'MAIN_UPDATE_STARTUP_FAILED',
                cause: expect.objectContaining({ pendingVersion: '1.1.0' }),
            },
        );
    });

    it('logs the already reported mismatch without another startup report', async () => {
        mocks.recordPendingUpdateStartup.mockResolvedValue({
            installationApplied: false,
            shouldReportMismatch: false,
            installRequestedAt: Date.now(),
            pendingVersion: '1.1.0',
            startupAttempts: 2,
            version: 1,
        });
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => {});
        await flushPromises();
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'idle', requestedHere: false });
        expect(mocks.logger.warn).toHaveBeenCalledWith(
            expect.stringContaining('Update to 1.1.0 was requested, but version 1.0.0 started instead.'),
            expect.anything(),
        );
        expect(mocks.logger.error).not.toHaveBeenCalled();
    });

    it('does not read the standalone update marker in the Store runtime', async () => {
        Object.defineProperty(process, 'platform', { configurable: true, value: 'win32' });
        Object.defineProperty(process, 'windowsStore', { configurable: true, value: true });
        mocks.recordPendingUpdateStartup.mockResolvedValue({
            installationApplied: false,
            shouldReportMismatch: true,
            installRequestedAt: Date.now(),
            pendingVersion: '1.1.0',
            startupAttempts: 1,
            version: 1,
        });
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => {});
        await flushPromises();
        expect(mocks.recordPendingUpdateStartup).not.toHaveBeenCalled();
        expect(mocks.logger.info).toHaveBeenCalledWith('Automatic updates disabled in this runtime');
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'unsupported', requestedHere: false });
    });

    function useStoredChannelSettings(initial: TMockSettings = {}) {
        const stored = { ...initial };
        mocks.loadSettings.mockImplementation(async () => ({ ...stored }));
        mocks.updateSettings.mockImplementation(async (mutate: TMockSettingsUpdater) => {
            Object.assign(stored, await mutate(stored));
            return { ...stored };
        });
        return stored;
    }

    const nightly = '1.1.0-nightly.20261215.2';

    it.each(['503', 'stable tag', 'offline'])('keeps the staged Stable update when Nightly opt-in fails (%s)', async (failure) => {
        const stored = useStoredChannelSettings({ skippedUpdateVersion: '1.0.9' });
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await stageDownloadedUpdate(updates, '1.1.0');
        expect(updates.getUpdateStatus().phase).toBe('downloaded');
        stored.skippedUpdateVersion = '1.2.0';
        const before = { ...stored };
        mocks.fetch.mockClear();
        if (failure === 'offline') {
            mocks.fetch.mockRejectedValueOnce(new Error('offline'));
        } else {
            mocks.fetch.mockResolvedValueOnce(failure === '503' ? createEmptyResponse(503) : createMetadataResponse('v1.3.0'));
        }
        await expect(updates.setUpdateChannel(requester, 'nightly')).resolves.toMatchObject({ channel: 'stable' });
        expect(mocks.fetch.mock.calls.map(([url]) => url)).toEqual(['https://updates.example.test/latest?channel=nightly']);
        expect(stored).toEqual(before);
        expect(updates.getUpdateStatus()).toMatchObject({ phase: 'downloaded', version: '1.1.0' });
    });

    it.each([
        ['win32', 'x64', 'latest-win-x64.yml', 404],
        ['win32', 'arm64', 'latest-win-arm64.yml', 404],
        ['darwin', 'arm64', 'latest-mac.yml', 503],
    ] as const)(
        'preserves the staged Stable update when a valid Nightly has no usable %s/%s feed',
        async (platform, arch, asset, status) => {
            Object.defineProperty(process, 'platform', { configurable: true, value: platform });
            Object.defineProperty(process, 'arch', { configurable: true, value: arch });
            const stored = useStoredChannelSettings();
            const updates = await loadUpdatesModule();
            updates.initializeUpdates(() => undefined);
            await stageDownloadedUpdate(updates, '1.1.0');
            stored.skippedUpdateVersion = '1.2.0';
            const before = { ...stored };
            mocks.fetch.mockClear();
            mocks.fetch
                .mockResolvedValueOnce(createMetadataResponse(`v${nightly}`))
                .mockResolvedValueOnce(createEmptyResponse(404))
                .mockResolvedValueOnce(createEmptyResponse(status));
            await expect(updates.setUpdateChannel(requester, 'nightly')).resolves.toMatchObject({ channel: 'stable' });
            expect(mocks.fetch.mock.calls.map(([url]) => url)).toEqual([
                'https://updates.example.test/latest?channel=nightly',
                `https://github.com/evb0110/evb-viewer/releases/download/v${nightly}/${asset}`,
                `https://mirror.example.test/nightly/releases/v${nightly}/${asset}`,
            ]);
            expect(mocks.fetch.mock.calls.slice(1).every(([, init]) => init.method === 'HEAD')).toBe(true);
            expect(stored).toEqual(before);
            expect(updates.getUpdateStatus()).toMatchObject({ phase: 'downloaded', version: '1.1.0' });
        },
    );

    it('keeps a valid Nightly selection when a later catalog check fails', async () => {
        const stored = useStoredChannelSettings({ updateChannel: 'nightly' });
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        mocks.fetch.mockResolvedValue(createEmptyResponse(503));
        await updates.triggerManualUpdateCheck(requester);
        expect(updates.getUpdateStatus().phase).toBe('error');
        expect(stored.updateChannel).toBe('nightly');
        expect(mocks.fetch.mock.calls.map(([url]) => url)).toEqual([
            'https://updates.example.test/latest?channel=nightly',
            'https://updates.example.test/latest',
        ]);
    });

    it('switches away from an active stable probe, persists the choice and only probes the nightly mirror', async () => {
        const stored = useStoredChannelSettings({ skippedUpdateVersion: '1.0.9', theme: 'dark' });
        const started = Promise.withResolvers<void>();
        let stableRequests = 0;
        mocks.fetch.mockImplementation(async (url: string, init: RequestInit) => {
            if (url === 'https://updates.example.test/latest') {
                stableRequests += 1;
                if (stableRequests === 1) {
                    return new Promise((_, reject) => {
                        init.signal?.addEventListener('abort', () => reject(init.signal?.reason), { once: true });
                        started.resolve();
                    });
                }
                return createMetadataResponse('v1.0.9');
            }
            if (url === 'https://updates.example.test/latest?channel=nightly') {
                return createMetadataResponse(`v${nightly}`);
            }
            return createEmptyResponse(url.startsWith('https://mirror.example.test/nightly/releases/') ? 200 : 404);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => mocks.autoUpdater.emit('update-available', { version: nightly }));
        const updates = await loadUpdatesModule();
        const statuses: IAppUpdateStatus[] = [];
        updates.initializeUpdates((status) => statuses.push(updates.projectUpdateStatusForWindow(status, requester.senderId)));
        const stableCheck = updates.triggerManualUpdateCheck({ senderId: 2 });
        await started.promise;
        await expect(updates.setUpdateChannel(requester, 'nightly')).resolves.toEqual({
            supported: true,
            channel: 'nightly',
            buildChannel: 'stable',
        });
        await stableCheck;
        await vi.advanceTimersByTimeAsync(0);
        expect(stored).toEqual({ theme: 'dark', updateChannel: 'nightly' });
        expect(statuses.map((status) => status.phase)).not.toContain('error');
        expect(statuses.at(-1)).toMatchObject({ phase: 'available', version: nightly, requestedHere: true });
        expect(updates.getUpdateStatus({ senderId: 2 }).requestedHere).toBe(false);
        expect(mocks.autoUpdater.setFeedURL).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                url: `https://mirror.example.test/nightly/releases/v${nightly}`,
            }),
        );
        expect(mocks.fetch.mock.calls.map(([url]) => url)).toEqual([
            'https://updates.example.test/latest',
            'https://updates.example.test/latest?channel=nightly',
            `https://github.com/evb0110/evb-viewer/releases/download/v${nightly}/latest-mac.yml`,
            `https://mirror.example.test/nightly/releases/v${nightly}/latest-mac.yml`,
            'https://updates.example.test/latest',
        ]);
        // A new main-process instance sees the saved preference without another write.
        await updates.shutdownUpdates();
        await expect((await loadUpdatesModule()).getUpdateChannel()).resolves.toMatchObject({ channel: 'nightly' });
    });

    it('offers a newer Stable release to Nightly subscribers using the Stable mirror', async () => {
        useStoredChannelSettings({ updateChannel: 'nightly' });
        mocks.app.getVersion.mockReturnValue(nightly);
        mocks.fetch.mockImplementation(async (url: string) => {
            if (url === 'https://updates.example.test/latest?channel=nightly') {
                return createMetadataResponse(`v${nightly}`);
            }
            if (url === 'https://updates.example.test/latest') {
                return createMetadataResponse('v1.1.0');
            }
            return createEmptyResponse(url.startsWith('https://mirror.example.test/releases/') ? 200 : 404);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () =>
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' }),
        );
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'available', version: '1.1.0' });
        expect(mocks.autoUpdater.setFeedURL).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                url: 'https://mirror.example.test/releases/v1.1.0',
            }),
        );
        expect(mocks.fetch.mock.calls.map(([url]) => url)).toEqual([
            'https://updates.example.test/latest?channel=nightly',
            'https://updates.example.test/latest',
            'https://github.com/evb0110/evb-viewer/releases/download/v1.1.0/latest-mac.yml',
            'https://mirror.example.test/releases/v1.1.0/latest-mac.yml',
        ]);
    });

    it('offers a newer Stable release when Nightly is paused and keeps Nightly subscription after installing Stable', async () => {
        useStoredChannelSettings({ updateChannel: 'nightly' });
        mocks.app.getVersion.mockReturnValue(nightly);
        mocks.fetch.mockImplementation(async (url: string) => {
            if (url === 'https://updates.example.test/latest?channel=nightly') {
                return createEmptyResponse(503);
            }
            if (url === 'https://updates.example.test/latest') {
                return createMetadataResponse('v1.1.0');
            }
            return createEmptyResponse(200);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () =>
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' }),
        );
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'available', version: '1.1.0' });

        // After installing Stable 1.1.0, the saved Nightly preference still picks up the next Nightly.
        await updates.shutdownUpdates();
        mocks.app.getVersion.mockReturnValue('1.1.0');
        const nextNightly = '1.1.1-nightly.20261216.1';
        mocks.fetch.mockImplementation(async (url: string) => {
            if (url === 'https://updates.example.test/latest?channel=nightly') {
                return createMetadataResponse(`v${nextNightly}`);
            }
            if (url === 'https://updates.example.test/latest') {
                return createMetadataResponse('v1.1.0');
            }
            return createEmptyResponse(200);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () =>
            mocks.autoUpdater.emit('update-available', { version: nextNightly }),
        );
        const reopened = await loadUpdatesModule();
        reopened.initializeUpdates(() => undefined);
        await expect(reopened.getUpdateChannel()).resolves.toMatchObject({ channel: 'nightly', buildChannel: 'stable' });
        await reopened.triggerManualUpdateCheck(requester);
        expect(reopened.getUpdateStatus(requester)).toMatchObject({ phase: 'available', version: nextNightly });
    });

    it('supersedes a downloaded Nightly when a newer Stable releases before install', async () => {
        useStoredChannelSettings({ updateChannel: 'nightly' });
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await stageDownloadedUpdate(updates, nightly);
        expect(updates.getUpdateStatus()).toMatchObject({ phase: 'downloaded', version: nightly });

        mocks.fetch.mockImplementation(async (url: string) => {
            if (url === 'https://updates.example.test/latest?channel=nightly') {
                return createMetadataResponse(`v${nightly}`);
            }
            if (url === 'https://updates.example.test/latest') {
                return createMetadataResponse('v1.1.0');
            }
            return createEmptyResponse(200);
        });
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'available', version: '1.1.0' });
    });

    it('discards a withdrawn downloaded Nightly when only an older Stable remains active', async () => {
        useStoredChannelSettings({ updateChannel: 'nightly' });
        mocks.app.getVersion.mockReturnValue(nightly);
        const withdrawnNightly = '1.2.0-nightly.20261216.1';
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await stageDownloadedUpdate(updates, withdrawnNightly);
        expect(updates.getUpdateStatus()).toMatchObject({ phase: 'downloaded', version: withdrawnNightly });

        mocks.fetch.mockImplementation(async (url: string) => {
            if (url === 'https://updates.example.test/latest?channel=nightly') {
                return createEmptyResponse(503);
            }
            if (url === 'https://updates.example.test/latest') {
                return createMetadataResponse('v1.1.0');
            }
            return createEmptyResponse(200);
        });
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'available', version: '1.1.0' });
    });

    it('drains a stale native check and ignores the previous feed’s late events when switching', async () => {
        useStoredChannelSettings();
        const started = Promise.withResolvers<void>();
        const release = Promise.withResolvers<void>();
        mocks.fetch.mockImplementation(async (url: string) => createMetadataResponse(url.includes('nightly') ? nightly : '1.0.9'));
        mocks.autoUpdater.checkForUpdates
            .mockImplementationOnce(async () => {
                started.resolve();
                await release.promise;
                mocks.autoUpdater.emit('update-available', { version: '1.0.9' });
                mocks.autoUpdater.emit('update-downloaded', { version: '1.0.9' });
            })
            .mockImplementationOnce(async () => mocks.autoUpdater.emit('update-available', { version: nightly }));
        const updates = await loadUpdatesModule();
        const statuses: IAppUpdateStatus[] = [];
        updates.initializeUpdates((status) => statuses.push(status));
        const stableCheck = updates.triggerManualUpdateCheck(requester);
        await started.promise;
        const change = updates.setUpdateChannel(requester, 'nightly');
        expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: false });
        release.resolve();
        await Promise.all([stableCheck, change]);
        await vi.advanceTimersByTimeAsync(0);
        expect(statuses.filter((status) => ['downloaded', 'available'].includes(status.phase)).map((status) => status.version)).toEqual([
            nightly,
        ]);
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
    });

    it('defaults nightly builds to nightly, clears the staged build and waits for a strictly newer stable release', async () => {
        const stored = useStoredChannelSettings();
        mocks.app.getVersion.mockReturnValue(nightly);
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await expect(updates.getUpdateChannel()).resolves.toMatchObject({ channel: 'nightly', buildChannel: 'nightly' });
        await stageDownloadedUpdate(updates, '1.1.0-nightly.20261215.10');
        expect(updates.getUpdateStatus().phase).toBe('downloaded');
        mocks.fetch.mockResolvedValue(createMetadataResponse('v1.0.9'));
        await updates.setUpdateChannel(requester, 'stable');
        await vi.advanceTimersByTimeAsync(0);
        expect(stored.updateChannel).toBe('stable');
        expect(updates.getUpdateStatus()).toMatchObject({ phase: 'no-update', version: nightly });
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: false });
        expect(mocks.autoUpdater.setFeedURL).toHaveBeenCalledOnce();
        mocks.fetch.mockResolvedValue(createMetadataResponse('v1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () =>
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' }),
        );
        await updates.triggerManualUpdateCheck(requester);
        expect(updates.getUpdateStatus()).toMatchObject({ phase: 'available', version: '1.1.0' });
    });

    it.each([
        ['stable', nightly, undefined],
        ['nightly', '1.1.0', '1.0.9'],
        ['nightly', '1.1.0-nightly.20260230.1', '1.0.9'],
        ['nightly', nightly, nightly],
        ['stable', '1.1.0-beta.1', undefined],
    ])(
        'rejects a %s metadata response advertising %s (stable %s) before probing its feed',
        async (updateChannel, primaryVersion, companionStableVersion) => {
            useStoredChannelSettings({ updateChannel });
            mocks.fetch.mockImplementation(async (url: string) => {
                if (url === 'https://updates.example.test/latest?channel=nightly') {
                    return createMetadataResponse(primaryVersion);
                }
                return createMetadataResponse(companionStableVersion ?? primaryVersion);
            });
            const updates = await loadUpdatesModule();
            updates.initializeUpdates(() => undefined);
            await updates.triggerManualUpdateCheck(requester);
            expect(updates.getUpdateStatus().phase).toBe('error');
            expect(mocks.fetch).toHaveBeenCalledTimes(updateChannel === 'nightly' ? 2 : 1);
            expect(mocks.autoUpdater.setFeedURL).not.toHaveBeenCalled();
        },
    );

    it.each(['update-available', 'update-downloaded'])('rejects a mismatched %s event from the pinned generic feed', async (event) => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('v1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () => mocks.autoUpdater.emit(event, { version: nightly }));
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        expect(updates.getUpdateStatus().phase).toBe('error');
        expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: false });
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
    });

    it('rejects channel changes on unsupported runtimes and while a download owns the installer', async () => {
        const updates = await loadUpdatesModule();
        Object.defineProperty(process, 'platform', { configurable: true, value: 'linux' });
        await expect(updates.getUpdateChannel()).resolves.toMatchObject({ supported: false });
        await expect(updates.setUpdateChannel(requester, 'nightly')).rejects.toThrow('not supported');
        Object.defineProperty(process, 'platform', { configurable: true, value: 'darwin' });
        updates.initializeUpdates(() => {});
        mocks.fetch.mockResolvedValue(createMetadataResponse('v1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () =>
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' }),
        );
        await updates.triggerManualUpdateCheck(requester);
        expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: true });
        await expect(updates.setUpdateChannel(requester, 'nightly')).rejects.toThrow('active update');
        expect(mocks.updateSettings).not.toHaveBeenCalled();
    });

    it('waits for explicit approval before downloading an available update', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });

        const updates = await loadUpdatesModule();
        const statuses: Array<Record<string, unknown>> = [];
        updates.initializeUpdates((statusFor) => statuses.push({ ...updates.projectUpdateStatusForWindow(statusFor, requester.senderId) }));

        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        expect(mocks.autoUpdater.autoDownload).toBe(false);
        expect(mocks.autoUpdater.downloadUpdate).not.toHaveBeenCalled();
        expect(statuses.at(-1)).toMatchObject({
            origin: 'manual',
            phase: 'available',
            version: '1.1.0',
        });

        expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: true });
        await flushPromises();
        expect(mocks.autoUpdater.downloadUpdate).toHaveBeenCalledOnce();
        expect(statuses.at(-1)).toMatchObject({
            origin: 'manual',
            phase: 'downloading',
            percent: null,
            version: '1.1.0',
        });
    });

    it('cancels and drains an active updater download during shutdown', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        let finishDownload: (() => void) | null = null;
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });
        mocks.autoUpdater.downloadUpdate.mockImplementation(
            () =>
                new Promise<void>((resolve) => {
                    finishDownload = resolve;
                }),
        );
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: true });
        await flushPromises();
        const cancellationToken = mocks.autoUpdater.downloadUpdate.mock.calls[0]?.[0] as { cancelled: boolean };

        const shutdownPromise = updates.shutdownUpdates();

        expect(cancellationToken.cancelled).toBe(true);
        const resolveDownload = finishDownload as (() => void) | null;
        resolveDownload?.();
        await expect(shutdownPromise).resolves.toBeUndefined();
    });

    it('lets a manual check complete after waiting for an automatic check already in flight', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));

        let resolveAutoCheck: (() => void) | null = null;
        mocks.autoUpdater.checkForUpdates.mockImplementation(() => {
            const callNumber = mocks.autoUpdater.checkForUpdates.mock.calls.length;
            mocks.autoUpdater.emit('checking-for-update');

            if (callNumber === 1) {
                return new Promise<void>((resolve) => {
                    resolveAutoCheck = () => {
                        mocks.autoUpdater.emit('update-not-available', { version: '1.0.0' });
                        resolve();
                    };
                });
            }

            mocks.autoUpdater.emit('update-not-available', { version: '1.0.0' });
            return Promise.resolve();
        });

        const updates = await loadUpdatesModule();
        const statuses: Array<Record<string, unknown>> = [];

        updates.initializeUpdates((statusFor) => {
            statuses.push({ ...updates.projectUpdateStatusForWindow(statusFor, requester.senderId) });
        });

        await vi.advanceTimersByTimeAsync(1_000);
        await flushPromises();

        const manualCheckPromise = updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        expect(statuses.at(-1)).toMatchObject({
            origin: 'manual',
            phase: 'checking',
        });

        const completeAutoCheck = resolveAutoCheck as (() => void) | null;
        if (completeAutoCheck) {
            completeAutoCheck();
        }
        await manualCheckPromise;
        await flushPromises();

        expect(mocks.autoUpdater.checkForUpdates).toHaveBeenCalledTimes(2);
        expect(statuses.at(-1)).toMatchObject({
            origin: 'manual',
            phase: 'no-update',
            version: '1.0.0',
        });
    });

    it('marks a manual result for the window that asked and for no other window', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.0.0'));

        const updates = await loadUpdatesModule();
        const pushedTo = new Map<number, Array<Record<string, unknown>>>();
        updates.initializeUpdates((statusFor) => {
            for (const senderId of [requester.senderId, 2]) {
                pushedTo.set(senderId, [
                    ...(pushedTo.get(senderId) ?? []),
                    { ...updates.projectUpdateStatusForWindow(statusFor, senderId) },
                ]);
            }
        });

        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        expect(pushedTo.get(requester.senderId)?.at(-1)).toMatchObject({
            origin: 'manual',
            phase: 'no-update',
            requestedHere: true,
        });
        expect(pushedTo.get(2)?.at(-1)).toMatchObject({
            origin: 'manual',
            phase: 'no-update',
            requestedHere: false,
        });
    });

    it('emits checking immediately for a manual check while rollout metadata is still in flight, keeping automatic polls quiet', async () => {
        const metadataDeferred = Promise.withResolvers<ReturnType<typeof createMetadataResponse>>();
        mocks.fetch.mockImplementationOnce(() => metadataDeferred.promise);

        const updates = await loadUpdatesModule();
        const statuses: IAppUpdateStatus[] = [];
        updates.initializeUpdates((statusFor) => {
            statuses.push({ ...updates.projectUpdateStatusForWindow(statusFor, requester.senderId) });
        });

        const manualCheck = updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        expect(statuses.at(-1)).toMatchObject({
            phase: 'checking',
            origin: 'manual',
            requestedHere: true,
        });

        metadataDeferred.resolve(createMetadataResponse('1.0.0'));
        await manualCheck;
        expect(statuses.at(-1)).toMatchObject({
            phase: 'no-update',
            origin: 'manual',
            requestedHere: true,
        });

        // Automatic background polls do not emit a checking state while querying metadata.
        const autoDeferred = Promise.withResolvers<ReturnType<typeof createMetadataResponse>>();
        mocks.fetch.mockImplementationOnce(() => autoDeferred.promise);
        statuses.length = 0;

        await vi.advanceTimersByTimeAsync(1_000);
        await flushPromises();
        expect(statuses.some((entry) => entry.phase === 'checking')).toBe(false);

        autoDeferred.resolve(createMetadataResponse('1.0.0'));
        await flushPromises();
    });

    it('does not use the mirror as an alternate release authority', async () => {
        mocks.fetch.mockImplementation(async (url: string, init?: { method?: string }) => {
            if (url === 'https://updates.example.test/latest') {
                throw new Error('landing blocked');
            }
            if (url === 'https://mirror.example.test/channels/stable.json') {
                return createMetadataResponse('1.1.0');
            }
            if (init?.method === 'HEAD' && url.startsWith('https://github.com/')) {
                throw new Error('github blocked');
            }
            if (init?.method === 'HEAD' && url === 'https://mirror.example.test/releases/v1.1.0/latest-mac.yml') {
                return createEmptyResponse(200);
            }
            throw new Error(`Unexpected request: ${url}`);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });

        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        expect(mocks.autoUpdater.setFeedURL).not.toHaveBeenCalled();
        expect(mocks.autoUpdater.checkForUpdates).not.toHaveBeenCalled();
    });

    it.each([
        {
            name: 'GitHub 404 followed by mirror rejection',
            github: 404,
            mirror: 'rejected',
        },
    ])('keeps one feed error inconclusive when the other feed is $name', async ({ github, mirror }) => {
        mocks.fetch.mockImplementation(async (url: string, init?: { method?: string }) => {
            if (url === 'https://updates.example.test/latest') {
                return createMetadataResponse('1.1.0');
            }
            if (init?.method !== 'HEAD') {
                throw new Error(`Unexpected request: ${url}`);
            }
            const isGithub = url.startsWith('https://github.com/');
            const outcome = isGithub ? github : mirror;
            if (outcome === 404) {
                return createEmptyResponse(404);
            }
            throw new Error(`${isGithub ? 'github' : 'mirror'} unavailable`);
        });

        const updates = await loadUpdatesModule();
        const statuses: Array<Record<string, unknown>> = [];
        updates.initializeUpdates((statusFor) => statuses.push({ ...updates.projectUpdateStatusForWindow(statusFor, requester.senderId) }));

        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        expect(mocks.autoUpdater.checkForUpdates).not.toHaveBeenCalled();
        expect(statuses.at(-1)).toMatchObject({
            origin: 'manual',
            phase: 'error',
            message: expect.stringContaining('Update feed verification failed:'),
        });
    });

    it.each(['1.0.0'])('discards a stale downloaded %s event and performs the next check normally', async (staleVersion) => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: staleVersion });
        });

        const updates = await loadUpdatesModule();
        const statuses: Array<Record<string, unknown>> = [];
        updates.initializeUpdates((statusFor) => statuses.push({ ...updates.projectUpdateStatusForWindow(statusFor, requester.senderId) }));

        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        expect(statuses.at(-1)).toMatchObject({
            origin: 'manual',
            phase: 'no-update',
            version: '1.0.0',
        });
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        expect(mocks.logger.warn).toHaveBeenCalledWith('Discarding downloaded update', {
            invalidVersion: staleVersion,
            context: 'download event',
            currentVersion: '1.0.0',
        });

        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-not-available', { version: '1.0.0' });
        });
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        expect(mocks.autoUpdater.checkForUpdates).toHaveBeenCalledTimes(2);
    });

    it('clears a downloaded candidate that became current before installation', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
        });

        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        mocks.app.getVersion.mockReturnValue('1.1.0');
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        expect(mocks.markUpdateInstallPending).not.toHaveBeenCalled();
        expect(mocks.autoUpdater.quitAndInstall).not.toHaveBeenCalled();
        expect(mocks.logger.warn).toHaveBeenCalledWith(
            'Update installation failed: Downloaded update 1.1.0 is not newer than the running version 1.1.0',
        );
    });

    it('routes downloaded update installation through the configured shutdown hook', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
        });

        const updates = await loadUpdatesModule();
        const installOrder: string[] = [];
        mocks.markUpdateInstallPending.mockImplementationOnce(async () => {
            installOrder.push('marker');
        });
        mocks.autoUpdater.quitAndInstall.mockImplementationOnce(() => {
            installOrder.push('quit');
        });
        const installAfterCleanup: Array<() => void | Promise<void>> = [];
        updates.configureUpdateInstallShutdown((install) => {
            installAfterCleanup.push(install);
        });

        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: true });
        expect(mocks.updateSettings).toHaveBeenCalled();
        expect(mocks.markUpdateInstallPending).not.toHaveBeenCalled();
        expect(mocks.autoUpdater.quitAndInstall).not.toHaveBeenCalled();

        const [install] = installAfterCleanup;
        expect(install).toBeTypeOf('function');
        if (typeof install !== 'function') {
            throw new Error('Expected shutdown hook to receive the update installer');
        }
        await install();
        expect(mocks.markUpdateInstallPending).toHaveBeenCalledWith('1.1.0');
        expect(mocks.autoUpdater.quitAndInstall).toHaveBeenCalledWith(false, true);
        expect(installOrder).toEqual(['marker', 'quit']);
    });

    it('does not install an update whose settings write finishes after system shutdown starts', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
        });
        const updates = await loadUpdatesModule();
        const preservation = Promise.withResolvers<undefined>();
        const app = {
            exit: vi.fn(),
            quit: vi.fn(),
        };
        const coordinator = createShutdownCoordinator({
            app,
            logger: {
                ...mocks.logger,
                debug: vi.fn(),
            },
            runPreservationSteps: () => preservation.promise,
            runBestEffortCleanupSteps: async () => {},
        });
        updates.configureUpdateInstallShutdown((install) => coordinator.requestGracefulQuit({ afterCleanup: install }));
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        const settingsWrite = Promise.withResolvers<undefined>();
        mocks.updateSettings.mockImplementationOnce(async () => {
            await settingsWrite.promise;
            return {};
        });
        const installation = updates.installDownloadedUpdate(requester);
        coordinator.requestSystemShutdown();
        settingsWrite.resolve(undefined);
        await installation;
        preservation.resolve(undefined);
        await vi.advanceTimersByTimeAsync(0);

        expect(mocks.autoUpdater.quitAndInstall).not.toHaveBeenCalled();
        expect(mocks.markUpdateInstallPending).not.toHaveBeenCalled();
        expect(app.quit).toHaveBeenCalledOnce();
    });

    it('refuses to install a cached update after an online check locally proves it is superseded', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
        });

        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        mocks.fetch.mockResolvedValue(createMetadataResponse('1.2.0'));
        mocks.autoUpdater.checkForUpdates.mockResolvedValue(undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        expect(mocks.markUpdateInstallPending).not.toHaveBeenCalled();
        expect(mocks.autoUpdater.quitAndInstall).not.toHaveBeenCalled();
        expect(mocks.logger.info).toHaveBeenCalledWith('Discarding cached downloaded update in favor of newer metadata release', {
            downloadedVersion: '1.1.0',
            latestVersion: '1.2.0',
        });
    });

    it('refuses a cached update after an online check locally proves its updater feed was yanked', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
        });

        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        mocks.fetch.mockImplementation(async (_url: string, init?: { method?: string }) => {
            if (init?.method === 'HEAD') {
                return createEmptyResponse(404);
            }
            return createMetadataResponse('1.1.0');
        });
        mocks.autoUpdater.checkForUpdates.mockResolvedValue(undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        expect(mocks.markUpdateInstallPending).not.toHaveBeenCalled();
        expect(mocks.autoUpdater.quitAndInstall).not.toHaveBeenCalled();
        expect(mocks.logger.warn).toHaveBeenCalledWith('Discarding cached downloaded update because its updater feed is unavailable', {
            downloadedVersion: '1.1.0',
        });
    });

    it('re-checks rollout eligibility with the persisted cohort cookie on direct install and blocks a withdrawn canary', async () => {
        const cohortCookie = 'cohort-canary-1234567890abcdef';
        const sentCookies: Array<string | null> = [];
        let serverTag = '1.2.0';
        mocks.session.defaultSession.cookies.get.mockResolvedValueOnce([]);
        mocks.fetch.mockImplementation(async (url: string, init?: { headers?: Headers; method?: string }) => {
            if (init?.method === 'HEAD') {
                return createEmptyResponse(200);
            }
            if (url === 'https://updates.example.test/latest') {
                sentCookies.push(new Headers(init?.headers).get('cookie'));
                return createMetadataResponse(
                    serverTag,
                    sentCookies.length === 1 ? `evb_release_cohort=${cohortCookie}; Path=/; HttpOnly` : undefined,
                );
            }
            return createEmptyResponse(200);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.2.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.2.0' });
        });

        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        // Rollout endpoint withdraws 1.2.0 and falls back to the running stable 1.0.0.
        // Exercise fractional monotonic clock deltas (which AbortSignal.timeout rejects
        // unless ceiled to an integer) alongside a backward wall-clock jump.
        let monotonicNow = 10_000.011958;
        const perfSpy = vi.spyOn(performance, 'now').mockImplementation(() => {
            monotonicNow += 0.011958;
            return monotonicNow;
        });
        const wallSpy = vi.spyOn(Date, 'now').mockReturnValue(Date.now() - 3_600_000);
        try {
            serverTag = '1.0.0';
            await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        } finally {
            perfSpy.mockRestore();
            wallSpy.mockRestore();
        }
        expect(sentCookies).toEqual([null, `evb_release_cohort=${cohortCookie}`]);
        expect(mocks.session.defaultSession.cookies.set).toHaveBeenCalledWith(
            expect.objectContaining({ name: 'evb_release_cohort', value: cohortCookie }),
        );
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'no-update', version: '1.0.0' });
        expect(mocks.markUpdateInstallPending).not.toHaveBeenCalled();
        expect(mocks.autoUpdater.quitAndInstall).not.toHaveBeenCalled();
        expect(mocks.logger.warn).toHaveBeenCalledWith('Discarding cached downloaded update because release metadata rolled back', {
            downloadedVersion: '1.2.0',
            latestVersion: '1.0.0',
        });
    });

    it('reconfigures the updater feed when downloading the replacement stable release after a canary rollback', async () => {
        let serverTag = '1.2.0';
        mocks.fetch.mockImplementation(async (url: string, init?: { method?: string }) => {
            if (init?.method === 'HEAD') {
                return createEmptyResponse(200);
            }
            if (url === 'https://updates.example.test/latest') {
                return createMetadataResponse(serverTag);
            }
            return createEmptyResponse(200);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.2.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.2.0' });
        });

        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        serverTag = '1.1.0';
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'available', version: '1.1.0' });
        expect(mocks.markUpdateInstallPending).not.toHaveBeenCalled();
        expect(mocks.autoUpdater.quitAndInstall).not.toHaveBeenCalled();

        mocks.autoUpdater.setFeedURL.mockClear();
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () => {
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });
        mocks.autoUpdater.downloadUpdate.mockImplementationOnce(async () => {
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
            return [];
        });
        expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: true });
        await vi.advanceTimersByTimeAsync(0);
        await flushPromises();

        expect(mocks.autoUpdater.setFeedURL).toHaveBeenCalledWith(expect.objectContaining({ url: expect.stringMatching(/\/v1\.1\.0$/u) }));
        expect(mocks.autoUpdater.downloadUpdate).toHaveBeenCalledOnce();
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'downloaded', version: '1.1.0' });
    });

    it('still installs an already-downloaded update when install-time rollout verification is offline', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
        });

        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        mocks.fetch.mockRejectedValue(Object.assign(new Error('offline'), { code: 'ENETUNREACH' }));
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: true });
        expect(mocks.markUpdateInstallPending).toHaveBeenCalledWith('1.1.0');
        expect(mocks.autoUpdater.quitAndInstall).toHaveBeenCalledWith(false, true);
    });

    it('completes an ordinary quit without installing when a held Restart candidate is later withdrawn', async () => {
        let serverTag = '1.2.0';
        mocks.fetch.mockImplementation(async (url: string, init?: { method?: string }) => {
            if (init?.method === 'HEAD') {
                return createEmptyResponse(200);
            }
            if (url === 'https://updates.example.test/latest') {
                return createMetadataResponse(serverTag);
            }
            return createEmptyResponse(200);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.2.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.2.0' });
        });

        const updates = await loadUpdatesModule();
        let held = true;
        const app = { exit: vi.fn(), quit: vi.fn() };
        const coordinator = createShutdownCoordinator({
            app,
            logger: { ...mocks.logger, debug: vi.fn() },
            runPreservationSteps: async (context) => {
                if (held) {
                    context.retryablePreservationFailure = true;
                }
            },
            runBestEffortCleanupSteps: async () => {},
        });
        updates.configureUpdateInstallShutdown((install, onHeld) => coordinator.requestGracefulQuit({ afterCleanup: install, onHeld }));
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        // First Restart is held by a retryable preservation failure; coordinator retains afterCleanup.
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: true });
        await vi.advanceTimersByTimeAsync(0);
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'downloaded', reason: 'restart-held', version: '1.2.0' });

        // Server withdraws 1.2.0; second Restart rejects and clears the downloaded candidate.
        serverTag = '1.0.0';
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: false });
        expect(updates.getUpdateStatus(requester)).toMatchObject({ phase: 'no-update', version: '1.0.0' });

        // Later ordinary Quit must not install the withdrawn candidate.
        held = false;
        coordinator.requestGracefulQuit();
        await vi.advanceTimersByTimeAsync(0);
        expect(mocks.markUpdateInstallPending).not.toHaveBeenCalled();
        expect(mocks.autoUpdater.quitAndInstall).not.toHaveBeenCalled();
        expect(mocks.app.quit).toHaveBeenCalledOnce();
    });

    it('aborts installation when the diagnostic health marker cannot be written', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.markUpdateInstallPending.mockRejectedValueOnce(new Error('disk is read-only'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
        });

        const updates = await loadUpdatesModule();

        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        await flushPromises();

        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: true });
        expect(updates.getUpdateStatus().reason).toBe('install-preparation-failed');
        expect(mocks.logger.error).toHaveBeenCalledWith(
            'Update installation aborted: failed to write update health marker: disk is read-only',
            {
                code: 'MAIN_UPDATE_INSTALL_PREPARATION_FAILED',
                cause: expect.any(Error),
            },
        );
        expect(mocks.autoUpdater.quitAndInstall).not.toHaveBeenCalled();
    });

    it('rejects oversized release metadata before reading its body', async () => {
        vi.resetModules();
        const metadata = await import('@electron/updates/fetchLatestReleaseMetadataVersion');
        const response = new Response('{"release":{"tag":"1.1.0"}}', { headers: { 'content-length': String(16 * 1024 + 1) } });
        mocks.fetch.mockResolvedValue(response);

        await expect(metadata.fetchLatestReleaseMetadataVersion('https://updates.example.test/latest', mocks.logger)).rejects.toThrow(
            'maximum allowed response size',
        );

        mocks.fetch.mockResolvedValue(new Response(new Uint8Array(16 * 1024 + 1)));
        await expect(metadata.fetchLatestReleaseMetadataVersion('https://updates.example.test/latest', mocks.logger)).rejects.toThrow(
            'maximum allowed response size',
        );
    });

    it('budgets a 20 s client timeout for rollout metadata requests', async () => {
        vi.resetModules();
        const timeoutSpy = vi.spyOn(AbortSignal, 'timeout');
        const metadata = await import('@electron/updates/fetchLatestReleaseMetadataVersion');
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));

        await expect(metadata.fetchLatestReleaseMetadataVersion('https://updates.example.test/latest', mocks.logger)).resolves.toBe(
            '1.1.0',
        );
        expect(timeoutSpy).toHaveBeenCalledWith(20_000);
    });

    it('keeps a download that lost its connection retryable', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });
        mocks.autoUpdater.downloadUpdate.mockRejectedValueOnce(Object.assign(new Error('socket hang up'), { code: 'ECONNRESET' }));
        const updates = await loadUpdatesModule();
        updates.initializeUpdates(() => undefined);
        await updates.triggerManualUpdateCheck(requester);
        updates.downloadAvailableUpdate(requester);
        await vi.advanceTimersByTimeAsync(0);

        expect(updates.getUpdateStatus(requester)).toMatchObject({
            phase: 'error',
            reason: 'download-failed',
            version: '1.1.0',
            requestedHere: true,
        });
        expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: true });
    });

    it('shows the restart once it is requested and returns to ready when the quit is held', async () => {
        const updates = await loadUpdatesModule();
        const statuses: IAppUpdateStatus[] = [];
        const held: Array<() => void> = [];
        updates.configureUpdateInstallShutdown((_install, onHeld) => {
            held.push(onHeld);
        });
        updates.initializeUpdates((statusFor) => {
            statuses.push(updates.projectUpdateStatusForWindow(statusFor, requester.senderId));
        });
        await stageDownloadedUpdate(updates);

        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: true });
        expect(statuses.at(-1)).toMatchObject({ phase: 'installing', version: '1.1.0', requestedHere: true });

        held[0]?.();
        expect(statuses.at(-1)).toMatchObject({
            phase: 'downloaded',
            reason: 'restart-held',
            version: '1.1.0',
            requestedHere: true,
        });
        // A second request installs the same download.
        await expect(updates.installDownloadedUpdate(requester)).resolves.toEqual({ started: true });
        expect(held).toHaveLength(2);
    });

    it('quits after cleanup when the native installer fails after it was started', async () => {
        const updates = await loadUpdatesModule();
        const installs: Array<() => Promise<void>> = [];
        updates.configureUpdateInstallShutdown((install) => {
            installs.push(install);
        });
        updates.initializeUpdates(() => undefined);
        await stageDownloadedUpdate(updates);
        await updates.installDownloadedUpdate(requester);
        await installs[0]?.();
        expect(mocks.autoUpdater.quitAndInstall).toHaveBeenCalledWith(false, true);
        expect(mocks.app.quit).not.toHaveBeenCalled();

        // Squirrel reports its failure only after quitAndInstall returned.
        mocks.autoUpdater.emit('error', new Error('No space left on device'));
        expect(mocks.app.quit).toHaveBeenCalledOnce();
    });

    it('refreshes a stale available offer before downloading so the newest release is fetched', async () => {
        let offeredVersion = '1.1.0';
        mocks.fetch.mockImplementation(async (_url: string, init?: { method?: string }) => {
            if (init?.method === 'HEAD') {
                return createEmptyResponse(200);
            }
            return createMetadataResponse(offeredVersion);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: offeredVersion });
        });
        mocks.autoUpdater.downloadUpdate.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-downloaded', { version: offeredVersion });
            return [];
        });

        const updates = await loadUpdatesModule();
        let monotonicNowMs = 1_000;
        const performanceNowSpy = vi.spyOn(performance, 'now').mockImplementation(() => monotonicNowMs);
        const statuses: Array<Record<string, unknown>> = [];
        updates.initializeUpdates((statusFor) => {
            statuses.push({ ...updates.projectUpdateStatusForWindow(statusFor, requester.senderId) });
        });

        try {
            await updates.triggerManualUpdateCheck(requester);
            await flushPromises();
            expect(statuses.at(-1)).toMatchObject({
                phase: 'available',
                version: '1.1.0',
            });

            offeredVersion = '1.2.0';
            monotonicNowMs += 5 * 60_000;
            expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: true });
            await vi.advanceTimersByTimeAsync(0);

            expect(mocks.autoUpdater.setFeedURL).toHaveBeenLastCalledWith({
                provider: 'generic',
                url: 'https://github.com/evb0110/evb-viewer/releases/download/v1.2.0',
                useMultipleRangeRequest: false,
            });
            expect(mocks.autoUpdater.downloadUpdate).toHaveBeenCalledOnce();
            expect(statuses.at(-1)).toMatchObject({
                phase: 'downloaded',
                origin: 'auto',
                version: '1.2.0',
                percent: 100,
            });
        } finally {
            performanceNowSpy.mockRestore();
        }
    });

    it('keeps a stale offer stale after a transient refresh failure and reconfigures feed when refresh falls back to mirror', async () => {
        let failMetadata = false;
        let blockGithubHead = false;
        mocks.fetch.mockImplementation(async (url: string, init?: { method?: string }) => {
            if (url === 'https://updates.example.test/latest') {
                if (failMetadata) {
                    throw new Error('temporary network outage');
                }
                return createMetadataResponse('1.1.0');
            }
            if (init?.method === 'HEAD') {
                if (blockGithubHead && url.startsWith('https://github.com/')) {
                    return createEmptyResponse(404);
                }
                return createEmptyResponse(200);
            }
            throw new Error(`Unexpected request: ${url}`);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });
        mocks.autoUpdater.downloadUpdate.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
            return [];
        });

        const updates = await loadUpdatesModule();
        let monotonicNowMs = 1_000;
        const performanceNowSpy = vi.spyOn(performance, 'now').mockImplementation(() => monotonicNowMs);
        try {
            updates.initializeUpdates(() => {});
            await updates.triggerManualUpdateCheck(requester);
            await flushPromises();

            // Advance monotonic clock past staleness window; first download attempt hits transient metadata error.
            monotonicNowMs += 5 * 60_000;
            failMetadata = true;
            expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: true });
            await vi.advanceTimersByTimeAsync(0);
            // The offer stays, so the failure is one the user can retry.
            expect(updates.getUpdateStatus(requester)).toMatchObject({
                phase: 'error',
                reason: 'download-failed',
            });
            expect(mocks.autoUpdater.downloadUpdate).not.toHaveBeenCalled();

            // Retry still re-verifies because the candidate remained stale; GitHub HEAD 404s so mirror wins.
            failMetadata = false;
            blockGithubHead = true;
            expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: true });
            await vi.advanceTimersByTimeAsync(0);

            expect(mocks.autoUpdater.setFeedURL).toHaveBeenLastCalledWith({
                provider: 'generic',
                url: 'https://mirror.example.test/releases/v1.1.0',
                useMultipleRangeRequest: false,
            });
            expect(mocks.autoUpdater.downloadUpdate).toHaveBeenCalledOnce();
            expect(updates.getUpdateStatus(requester)).toMatchObject({
                phase: 'downloaded',
                origin: 'auto',
                version: '1.1.0',
            });
        } finally {
            performanceNowSpy.mockRestore();
        }
    });

    it('does not let a backward wall-clock jump extend the stale-offer refresh window', async () => {
        let offeredVersion = '1.1.0';
        mocks.fetch.mockImplementation(async (_url: string, init?: { method?: string }) => {
            if (init?.method === 'HEAD') {
                return createEmptyResponse(200);
            }
            return createMetadataResponse(offeredVersion);
        });
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('update-available', { version: offeredVersion });
        });
        mocks.autoUpdater.downloadUpdate.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-downloaded', { version: offeredVersion });
            return [];
        });

        const updates = await loadUpdatesModule();
        let monotonicNowMs = 1_000;
        const performanceNowSpy = vi.spyOn(performance, 'now').mockImplementation(() => monotonicNowMs);
        try {
            updates.initializeUpdates(() => {});
            await updates.triggerManualUpdateCheck(requester);
            await flushPromises();

            // Jump wall-clock Date.now() backward by an hour while monotonic time crosses STALE_OFFER_REFRESH_MS.
            offeredVersion = '1.3.0';
            vi.setSystemTime(Date.now() - 60 * 60_000);
            monotonicNowMs += 5 * 60_000;
            expect(updates.downloadAvailableUpdate(requester)).toEqual({ started: true });
            await vi.advanceTimersByTimeAsync(0);

            expect(mocks.autoUpdater.setFeedURL).toHaveBeenLastCalledWith({
                provider: 'generic',
                url: 'https://github.com/evb0110/evb-viewer/releases/download/v1.3.0',
                useMultipleRangeRequest: false,
            });
            expect(mocks.autoUpdater.downloadUpdate).toHaveBeenCalledOnce();
        } finally {
            performanceNowSpy.mockRestore();
        }
    });
    function fanout(updates: Awaited<ReturnType<typeof loadUpdatesModule>>) {
        const events: IAppUpdateStatus[][] = [];
        updates.initializeUpdates((statusFor) =>
            events.push([1, 2, 3].map((id) => ({ ...updates.projectUpdateStatusForWindow(statusFor, id) }))),
        );
        return events;
    }
    it('publishes one failure restricted to the asker when check rejects', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        const failure = new Error('feed transport failed');
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('checking-for-update');
            mocks.autoUpdater.emit('error', failure);
            throw failure;
        });
        const updates = await loadUpdatesModule();
        const events = fanout(updates);
        await updates.triggerManualUpdateCheck({ senderId: 1 });
        const errors = events.filter((e) => e[0]!.phase === 'error');

        expect(errors.length).toBe(1);
        expect(errors.every((e) => e[0]!.requestedHere === true && e[1]!.requestedHere === false && e[2]!.requestedHere === false)).toBe(
            true,
        );
    });
    it('publishes one result when two windows start the same check together', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });
        const owner = await loadUpdatesModule();
        const events = fanout(owner);
        await Promise.all([owner.triggerManualUpdateCheck({ senderId: 1 }), owner.triggerManualUpdateCheck({ senderId: 2 })]);
        const results = events.filter((event) => event[0]!.phase === 'available');
        expect(results).toHaveLength(1);
        expect(results[0]!.map((status) => status.requestedHere)).toEqual([true, true, false]);
    });

    it('keeps a closed asker from retargeting its result to surviving windows', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        const { promise: gate, resolve: release } = Promise.withResolvers<undefined>();
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            await gate;
            mocks.autoUpdater.emit('update-not-available', { version: '1.0.0' });
        });
        const updates = await loadUpdatesModule();
        const events = fanout(updates);
        const check = updates.triggerManualUpdateCheck({ senderId: 99 });
        await vi.advanceTimersByTimeAsync(0);
        release(undefined);
        await check;
        expect(events.at(-1)!.map((s) => s.requestedHere)).toEqual([false, false, false]);
    });
    async function renderers(owner: Awaited<ReturnType<typeof loadUpdatesModule>>, ids = [1, 2, 3]) {
        vi.stubGlobal('ref', ref);
        vi.stubGlobal('computed', computed);
        vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
        const listeners = new Map<number, (status: IAppUpdateStatus) => void>();
        const result: Array<ReturnType<typeof useAppUpdates>> = [];
        owner.initializeUpdates((statusFor) => {
            for (const id of [1, 2, 3]) {
                const projected = owner.projectUpdateStatusForWindow(statusFor, id);
                listeners.get(id)?.(projected);
            }
        });
        for (const id of ids) {
            vi.resetModules();
            rendererPlatform = createElectronPlatformApiFixture({
                updates: {
                    getState: async () => owner.getUpdateStatus({ senderId: id }),
                    onStatus: (listener) => {
                        listeners.set(id, listener);
                        return () => {
                            listeners.delete(id);
                        };
                    },
                    check: () => owner.triggerManualUpdateCheck({ senderId: id }),
                    download: async () => owner.downloadAvailableUpdate({ senderId: id }),
                },
            });
            const { useAppUpdates } = await import('@app/composables/useAppUpdates');
            const ui = useAppUpdates();
            await ui.ensureInitialized();
            result.push(ui);
        }
        return result;
    }

    it('does not reopen a closed completed check or replay an up-to-date notice when its renderer hydrates again', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.0.0'));
        const owner = await loadUpdatesModule();
        const [asking] = await renderers(owner, [1]);
        await asking!.checkForUpdates();
        expect(asking!.status.value).toMatchObject({
            phase: 'no-update',
            origin: 'manual',
            requestedHere: true,
        });
        expect(asking!.dialog.value.open).toBe(false);
        const [reloaded] = await renderers(owner, [1]);
        expect(reloaded!.status.value).toMatchObject({
            phase: 'no-update',
            origin: 'manual',
        });
        expect(reloaded!.status.value.requestedHere).not.toBe(true);
        expect(reloaded!.dialog.value.open).toBe(false);

        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementationOnce(async () => {
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });
        await reloaded!.checkForUpdates();
        expect(reloaded!.dialog.value.open).toBe(true);
        reloaded!.closeDialog();
        const [reloadedAfterOffer] = await renderers(owner, [1]);
        expect(reloadedAfterOffer!.status.value).toMatchObject({
            phase: 'available',
            origin: 'manual',
        });
        expect(reloadedAfterOffer!.status.value.requestedHere).not.toBe(true);
        expect(reloadedAfterOffer!.dialog.value.open).toBe(false);
    });

    it('keeps joined renderers non-blocking during download and surfaces its failure only to requesters', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });
        const owner = await loadUpdatesModule();
        const ui = await renderers(owner);
        await owner.triggerManualUpdateCheck({ senderId: 1 });
        await owner.triggerManualUpdateCheck({ senderId: 2 });
        const gate = Promise.withResolvers<undefined>();
        mocks.autoUpdater.downloadUpdate.mockImplementation(async () => {
            await gate.promise;
            const failure = new Error('download failed');
            mocks.autoUpdater.emit('error', failure);
            throw failure;
        });
        owner.downloadAvailableUpdate({ senderId: 1 });
        await flushPromises();
        owner.downloadAvailableUpdate({ senderId: 2 });
        const progress = { ...ui[1]!.dialog.value };
        gate.resolve(undefined);
        await vi.advanceTimersByTimeAsync(0);
        expect(progress).toMatchObject({
            open: false,
            phase: 'downloading',
            kind: 'status',
        });
        expect(ui[1]!.dialog.value).toMatchObject({
            open: true,
            phase: 'error',
            kind: 'status',
        });
        expect(ui[2]!.dialog.value.open).toBe(false);
    });

    it('presents an unreceived startup failure once after a late first subscription', async () => {
        mocks.recordPendingUpdateStartup.mockResolvedValue({
            installationApplied: false,
            shouldReportMismatch: true,
            installRequestedAt: Date.now(),
            pendingVersion: '1.1.0',
            startupAttempts: 1,
            version: 1,
        });
        const owner = await loadUpdatesModule();
        owner.initializeUpdates(() => {});
        await vi.advanceTimersByTimeAsync(0);
        const [first] = await renderers(owner, [1]);
        expect(first!.dialog.value).toMatchObject({
            open: true,
            phase: 'error',
        });
        expect(first!.dialog.value.failure).not.toBeNull();
        first!.closeDialog();
        const [reloaded] = await renderers(owner, [1]);
        expect(reloaded!.dialog.value.open).toBe(false);
        const [newWindow] = await renderers(owner, [2]);
        expect(newWindow!.dialog.value.open).toBe(false);
    });

    it('a delayed install error remains attributed to the approving window', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => mocks.autoUpdater.emit('update-available', { version: '1.1.0' }));
        const owner = await loadUpdatesModule();
        const ui = await renderers(owner);
        let install: (() => Promise<void>) | undefined;
        owner.configureUpdateInstallShutdown((callback) => {
            install = callback;
        });
        await owner.triggerManualUpdateCheck({ senderId: 1 });
        mocks.autoUpdater.downloadUpdate.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
            return [];
        });
        owner.downloadAvailableUpdate({ senderId: 1 });
        await vi.advanceTimersByTimeAsync(0);
        expect(install).toBeUndefined();
        await owner.installDownloadedUpdate({ senderId: 1 });
        expect(install).toBeDefined();
        await install!();
        mocks.autoUpdater.emit('error', new Error('Squirrel rejected the downloaded ZIP'));
        expect(ui.map((w) => w.dialog.value.open)).toEqual([true, false, false]);
    });

    it('repeated native install errors have one terminal presentation', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => mocks.autoUpdater.emit('update-available', { version: '1.1.0' }));
        const owner = await loadUpdatesModule();
        const events: IAppUpdateStatus[][] = [];
        owner.initializeUpdates((s) => events.push([1, 2, 3].map((id) => owner.projectUpdateStatusForWindow(s, id))));
        owner.configureUpdateInstallShutdown(() => {});
        await owner.triggerManualUpdateCheck({ senderId: 1 });
        mocks.autoUpdater.downloadUpdate.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
            return [];
        });
        owner.downloadAvailableUpdate({ senderId: 1 });
        await vi.advanceTimersByTimeAsync(0);
        await owner.installDownloadedUpdate({ senderId: 1 });
        const error = new Error('native install failed');
        mocks.autoUpdater.emit('error', error);
        mocks.autoUpdater.emit('error', error);
        const failures = events.filter((e) => e[0]!.phase === 'error');
        expect(failures).toHaveLength(1);
        expect(failures[0]!.map((s) => s.requestedHere)).toEqual([true, false, false]);
    });
    it('a rejected download does not later reopen a ready result', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => mocks.autoUpdater.emit('update-available', { version: '1.1.0' }));
        const owner = await loadUpdatesModule();
        const ui = await renderers(owner);
        let requestedInstall = false;
        owner.configureUpdateInstallShutdown(() => {
            requestedInstall = true;
        });
        await owner.triggerManualUpdateCheck({ senderId: 1 });
        const skipped = Promise.withResolvers<Record<string, unknown>>();
        mocks.loadSettings.mockImplementationOnce(() => skipped.promise);
        mocks.autoUpdater.downloadUpdate.mockImplementation(async () => {
            // AppUpdater.done dispatches update-downloaded before its final
            // cached-blockmap copy; that subsequent filesystem await can reject.
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
            throw new Error('EACCES copying current.blockmap after update-downloaded');
        });
        owner.downloadAvailableUpdate({ senderId: 1 });
        await vi.advanceTimersByTimeAsync(0);
        const failed = { ...ui[0]!.dialog.value };
        skipped.resolve({});
        await vi.advanceTimersByTimeAsync(0);
        expect(failed.phase).toBe('error');
        expect(ui[0]!.dialog.value).toMatchObject({
            phase: 'error',
            kind: 'status',
        });
        expect(requestedInstall).toBe(false);
    });

    it('keeps native installation errors outside the shipped shutdown path', async () => {
        mocks.fetch.mockResolvedValue(createMetadataResponse('1.1.0'));
        mocks.autoUpdater.checkForUpdates.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-available', { version: '1.1.0' });
        });
        mocks.autoUpdater.downloadUpdate.mockImplementation(async () => {
            mocks.autoUpdater.emit('update-downloaded', { version: '1.1.0' });
            return [];
        });
        const owner = await loadUpdatesModule();
        const events = fanout(owner);
        let install: (() => Promise<void>) | undefined;
        owner.configureUpdateInstallShutdown((callback) => {
            install = callback;
        });
        await owner.triggerManualUpdateCheck({ senderId: 1 });
        owner.downloadAvailableUpdate({ senderId: 1 });
        await vi.advanceTimersByTimeAsync(0);
        await owner.installDownloadedUpdate({ senderId: 1 });
        await owner.shutdownUpdates();
        await install!();
        mocks.autoUpdater.emit('error', new Error('native installer failed after cleanup'));
        expect(events.flat().filter((event) => event.phase === 'error')).toEqual([]);
    });

    it('a registered window without a subscription cannot consume the startup failure', async () => {
        const marker = Promise.withResolvers<IMockPendingUpdateStartup | null>();
        mocks.recordPendingUpdateStartup.mockImplementation(() => marker.promise);
        const owner = await loadUpdatesModule();
        // The production dispatcher enumerates registered BrowserWindows, even
        // before AppShell's mounted hook subscribes (or during a renderer reload).
        owner.initializeUpdates((snapshot) => {
            owner.projectUpdateStatusForWindow(snapshot, 1);
        });
        marker.resolve({
            installationApplied: false,
            shouldReportMismatch: true,
            installRequestedAt: Date.now(),
            pendingVersion: '1.1.0',
            startupAttempts: 1,
            version: 1,
        });
        await vi.advanceTimersByTimeAsync(0);
        const [late] = await renderers(owner, [1]);
        expect(late!.dialog.value).toMatchObject({
            open: true,
            phase: 'error',
            reason: 'install-not-confirmed',
        });
        late!.closeDialog();
        const later = await renderers(owner, [1, 2, 3]);
        expect(later.map((window) => window.dialog.value.open)).toEqual([false, false, false]);
    });
});

afterAll(() => {
    Object.defineProperty(process, 'execPath', {
        configurable: true,
        value: hostExecPath,
    });
    rmSync(writableBundle, {
        recursive: true,
        force: true,
    });
    Object.defineProperty(process, 'platform', {
        configurable: true,
        value: originalPlatform,
    });
    Object.defineProperty(process, 'arch', {
        configurable: true,
        value: originalArch,
    });
    Object.defineProperty(process, 'windowsStore', {
        configurable: true,
        value: originalWindowsStore,
    });
});
