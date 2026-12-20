import { BrowserWindow, Menu, screen } from 'electron';
import type { Event, Input, Rectangle } from 'electron';
import {
    HOST_ENVIRONMENT_ARGUMENT_PREFIX,
    HOST_PLATFORM_FEATURE,
    type IHostEnvironmentSnapshot,
    type IHostRasterBudgetSnapshot,
    type IHostWindowSize,
    type IHostWindowState,
    type IHostZenModeState,
    type THostPlatform,
} from '@contracts/hostPlatformFeature';
import {
    HOST_RASTER_POOL_MAX_BYTES,
    resolveHostWindowRasterShare,
    type THostMemoryPressureLevel,
    type THostResourceTier,
} from '@contracts/hostResourceProfile';
import { writeHostBugReportBundle } from '@electron/writeHostBugReportBundle';
import type { TFeatureEventMap, TFeatureMainBindings } from '@contracts/platformFeature';
import { tryGetHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';
import {
    getHostMemoryPressureLevel,
    onHostMemoryPressureChange,
    startHostMemoryPressureMonitor,
} from '@electron/resources/hostMemoryPressureMonitor';
import { getAllRegisteredAppWindows, onAppWindowRegistryChange } from '@electron/window/registry';
import { TITLE_BAR_HEIGHT } from '@electron/window/titleBar';
import { onWindowClosed } from '@electron/window/onWindowClosed';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

const logger = createLogger('host-env');

type THostEventMap = TFeatureEventMap<typeof HOST_PLATFORM_FEATURE>;

function sendHostEvent<TChannel extends Extract<keyof THostEventMap, string>>(
    webContents: Pick<BrowserWindow['webContents'], 'send'>,
    channel: TChannel,
    payload: THostEventMap[TChannel],
) {
    webContents.send(channel, payload);
}

const ZEN_EXIT_SETTLE_MS = 140;
const WINDOW_STATE_EVENT_TIMEOUT_MS = 220;

interface IZenWindowPlacement {
    bounds: Rectangle;
    wasMaximized: boolean;
}

const FALLBACK_RASTER_POOL_BYTES_BY_TIER: Record<THostResourceTier, number> = {
    low: 768 * 1024 ** 2,
    medium: HOST_RASTER_POOL_MAX_BYTES,
    high: HOST_RASTER_POOL_MAX_BYTES,
};

const zenWindowPlacementByWindow = new WeakMap<BrowserWindow, IZenWindowPlacement>();
const zenExitInProgressByWindow = new WeakSet<BrowserWindow>();
interface IHostEnvironmentBroadcastState {
    timeout: ReturnType<typeof setTimeout> | null;
    lastSentSnapshot: IHostEnvironmentSnapshot | null;
}
const hostEnvironmentBroadcastStateByWindow = new WeakMap<BrowserWindow, IHostEnvironmentBroadcastState>();
const lastSentRasterBudgetByWindow = new WeakMap<BrowserWindow, IHostRasterBudgetSnapshot>();
const lastSentMemoryPressureByWindow = new WeakMap<BrowserWindow, THostMemoryPressureLevel>();

function areHostRasterBudgetSnapshotsEqual(left: IHostRasterBudgetSnapshot, right: IHostRasterBudgetSnapshot) {
    return (
        left.maxRasterSurfaceBytes === right.maxRasterSurfaceBytes &&
        left.hostPoolBytes === right.hostPoolBytes &&
        left.windowCount === right.windowCount
    );
}

function resolveCurrentHostRasterBudgetSnapshot(): IHostRasterBudgetSnapshot | null {
    const resourceProfile = tryGetHostResourceProfileSnapshot();
    if (!resourceProfile) {
        return null;
    }
    const windowCount = Math.max(1, getAllRegisteredAppWindows().length);
    return resolveHostWindowRasterShare({
        totalRamBytes: resourceProfile.totalRamBytes,
        windowCount,
        fallbackPoolBytes: FALLBACK_RASTER_POOL_BYTES_BY_TIER[resourceProfile.tier],
    });
}

function sendHostRasterBudgetToWindow(window: BrowserWindow, snapshot: IHostRasterBudgetSnapshot, options: { force?: boolean } = {}) {
    if (window.isDestroyed()) {
        return;
    }
    const webContents = window.webContents;
    if (typeof webContents.isDestroyed === 'function' && webContents.isDestroyed()) {
        return;
    }
    const lastSent = lastSentRasterBudgetByWindow.get(window);
    if (!options.force && lastSent && areHostRasterBudgetSnapshotsEqual(lastSent, snapshot)) {
        return;
    }
    try {
        sendHostEvent(webContents, HOST_PLATFORM_FEATURE.eventChannels.onRasterBudgetChange, snapshot);
        lastSentRasterBudgetByWindow.set(window, snapshot);
    } catch (error) {
        logger.warn('Failed to send host raster budget update', { error: getErrorMessage(error) });
    }
}

export function broadcastHostRasterBudgetToAllWindows() {
    const snapshot = resolveCurrentHostRasterBudgetSnapshot();
    if (!snapshot) {
        return;
    }
    for (const window of getAllRegisteredAppWindows()) {
        sendHostRasterBudgetToWindow(window, snapshot);
    }
}

function snapshotHostRasterBudgetForWindow(window: BrowserWindow | null): IHostRasterBudgetSnapshot | null {
    const snapshot = resolveCurrentHostRasterBudgetSnapshot();
    if (snapshot && window && !window.isDestroyed()) {
        lastSentRasterBudgetByWindow.set(window, snapshot);
    }
    return snapshot;
}

function sendHostMemoryPressureToWindow(window: BrowserWindow, level: THostMemoryPressureLevel, options: { force?: boolean } = {}) {
    if (window.isDestroyed()) {
        return;
    }
    const webContents = window.webContents;
    if (typeof webContents.isDestroyed === 'function' && webContents.isDestroyed()) {
        return;
    }
    const lastSent = lastSentMemoryPressureByWindow.get(window);
    if (!options.force && lastSent === level) {
        return;
    }
    try {
        sendHostEvent(webContents, HOST_PLATFORM_FEATURE.eventChannels.onMemoryPressureChange, level);
        lastSentMemoryPressureByWindow.set(window, level);
    } catch (error) {
        logger.warn('Failed to send host memory pressure update', { error: getErrorMessage(error) });
    }
}

export function broadcastHostMemoryPressureToAllWindows(level: THostMemoryPressureLevel | null = getHostMemoryPressureLevel()) {
    if (level === null) {
        return;
    }
    for (const window of getAllRegisteredAppWindows()) {
        sendHostMemoryPressureToWindow(window, level);
    }
}

function snapshotHostMemoryPressureForWindow(window: BrowserWindow | null): THostMemoryPressureLevel | null {
    startHostMemoryPressureMonitor();
    const level = getHostMemoryPressureLevel();
    if (level !== null && window && !window.isDestroyed()) {
        lastSentMemoryPressureByWindow.set(window, level);
    }
    return level;
}

function resolvePlatform(): THostPlatform {
    if (process.platform === 'darwin') {
        return 'darwin';
    }
    if (process.platform === 'win32') {
        return 'win32';
    }
    return 'linux';
}

function readScaleFactorForWindow(window: BrowserWindow | null) {
    try {
        if (window && !window.isDestroyed()) {
            const bounds = window.getBounds();
            const display = screen.getDisplayNearestPoint({
                x: bounds.x + Math.floor(bounds.width / 2),
                y: bounds.y + Math.floor(bounds.height / 2),
            });
            return display.scaleFactor;
        }
    } catch (error) {
        logger.warn('Failed to read window display scale factor', { error: getErrorMessage(error) });
    }

    try {
        return screen.getPrimaryDisplay().scaleFactor;
    } catch (error) {
        logger.warn('Failed to read primary display scale factor', { error: getErrorMessage(error) });
        return 1;
    }
}

function snapshotHostEnvironmentForWindow(window: BrowserWindow | null): IHostEnvironmentSnapshot {
    return {
        platform: resolvePlatform(),
        osScaleFactor: readScaleFactorForWindow(window),
    };
}

// A window's arguments are fixed before it exists, so this reads the display
// its creation bounds fall on; `getEnvironment` and the change event follow
// the window afterwards.
export function encodeHostEnvironmentArgument(windowBounds: Rectangle) {
    const snapshot: IHostEnvironmentSnapshot = {
        platform: resolvePlatform(),
        osScaleFactor: screen.getDisplayMatching(windowBounds).scaleFactor,
    };
    const encodedSnapshot = Buffer.from(JSON.stringify(snapshot), 'utf8').toString('base64url');
    return `${HOST_ENVIRONMENT_ARGUMENT_PREFIX}${encodedSnapshot}`;
}

function isWindowInHostZenMode(window: BrowserWindow) {
    return process.platform === 'darwin' ? window.isSimpleFullScreen() || window.isFullScreen() : window.isFullScreen();
}

function delay(ms: number) {
    return new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, ms);
        timer.unref();
    });
}

function focusZenWindowContents(window: BrowserWindow) {
    if (window.isDestroyed()) {
        return;
    }

    try {
        window.focus();
        window.webContents.focus();
    } catch (error) {
        logger.warn('Failed to focus zen window contents', { error: getErrorMessage(error) });
    }
}

function captureZenWindowPlacement(window: BrowserWindow) {
    if (zenWindowPlacementByWindow.has(window)) {
        return;
    }

    try {
        zenWindowPlacementByWindow.set(window, {
            bounds: window.getBounds(),
            wasMaximized: window.isMaximized(),
        });
    } catch (error) {
        logger.warn('Failed to capture pre-zen window placement', { error: getErrorMessage(error) });
    }
}

function resolveZenRestoreBounds(placement: IZenWindowPlacement) {
    if (!placement.wasMaximized) {
        return placement.bounds;
    }

    try {
        return screen.getDisplayMatching(placement.bounds).workArea;
    } catch (error) {
        logger.warn('Failed to resolve maximized restore bounds', { error: getErrorMessage(error) });
        return placement.bounds;
    }
}

function restoreZenWindowPlacement(window: BrowserWindow, options: { preservePlacement?: boolean } = {}) {
    if (window.isDestroyed() || isWindowInHostZenMode(window)) {
        return;
    }

    const placement = zenWindowPlacementByWindow.get(window);
    if (!placement) {
        return;
    }

    try {
        window.setBounds(resolveZenRestoreBounds(placement), false);
        focusZenWindowContents(window);
    } catch (error) {
        logger.warn('Failed to restore pre-zen window placement', { error: getErrorMessage(error) });
    }

    if (options.preservePlacement !== true) {
        zenWindowPlacementByWindow.delete(window);
    }
}

// Resolves on the native event that confirms the state, or after a bounded wait
// when the platform never sends one; callers read the state afterwards.
async function waitForWindowStateEvent(
    window: BrowserWindow,
    event: 'enter-full-screen' | 'leave-full-screen' | 'unmaximize',
    isReached: () => boolean,
) {
    // Each of these events has the same argument-free listener; Electron types them per name.
    const eventName = event as 'unmaximize';
    if (window.isDestroyed() || isReached()) {
        return;
    }

    await new Promise<void>((resolve) => {
        const finish = () => {
            clearTimeout(timer);
            window.removeListener(eventName, finish);
            resolve();
        };
        const timer = setTimeout(finish, WINDOW_STATE_EVENT_TIMEOUT_MS);
        timer.unref();
        window.once(eventName, finish);
    });
}

function waitForHostZenModeState(window: BrowserWindow, active: boolean) {
    return waitForWindowStateEvent(
        window,
        active ? 'enter-full-screen' : 'leave-full-screen',
        () => isWindowInHostZenMode(window) === active,
    );
}

function snapshotHostZenModeForWindow(window: BrowserWindow | null): IHostZenModeState {
    if (!window || window.isDestroyed()) {
        return {
            active: false,
            supported: false,
        };
    }

    return {
        active: isWindowInHostZenMode(window),
        supported: true,
    };
}

export async function setHostZenModeForWindow(window: BrowserWindow | null, active: boolean): Promise<IHostZenModeState> {
    if (!window || window.isDestroyed()) {
        return {
            active: false,
            supported: false,
        };
    }

    const currentlyActive = isWindowInHostZenMode(window);
    if (active) {
        if (!currentlyActive) {
            captureZenWindowPlacement(window);
        }

        if (process.platform === 'darwin') {
            window.setSimpleFullScreen(true);
        } else {
            window.setFullScreen(true);
        }
        focusZenWindowContents(window);

        const snapshot = {
            active: true,
            supported: true,
        };
        broadcastHostZenModeForWindow(window, snapshot);
        return snapshot;
    } else {
        zenExitInProgressByWindow.add(window);
        try {
            if (process.platform === 'darwin') {
                if (window.isSimpleFullScreen()) {
                    window.setSimpleFullScreen(false);
                }
                if (window.isFullScreen()) {
                    window.setFullScreen(false);
                }
            } else {
                window.setFullScreen(false);
            }

            restoreZenWindowPlacement(window, { preservePlacement: true });
            await waitForHostZenModeState(window, false);
            restoreZenWindowPlacement(window, { preservePlacement: true });
            await delay(ZEN_EXIT_SETTLE_MS);
            restoreZenWindowPlacement(window);
        } finally {
            zenExitInProgressByWindow.delete(window);
        }
    }

    const snapshot = {
        active: isWindowInHostZenMode(window),
        supported: true,
    };
    broadcastHostZenModeForWindow(window, snapshot);
    return snapshot;
}

function snapshotHostWindowStateForWindow(window: BrowserWindow): IHostWindowState {
    const [contentWidth, contentHeight] = window.getContentSize();
    const workArea = screen.getDisplayMatching(window.getBounds()).workAreaSize;
    return {
        fullScreen: isWindowInHostZenMode(window),
        maximized: window.isMaximized(),
        supported: true,
        ...(contentWidth && contentHeight
            ? {
                  contentSize: {
                      width: contentWidth,
                      height: contentHeight,
                  },
              }
            : {}),
        workAreaSize: {
            width: workArea.width,
            height: workArea.height,
        },
    };
}

// Changes only this window's own state and never focuses or shows it.
export async function restoreHostNormalWindowForWindow(
    window: BrowserWindow | null,
    contentSize?: IHostWindowSize,
): Promise<IHostWindowState> {
    if (!window || window.isDestroyed()) {
        return {
            fullScreen: false,
            maximized: false,
            supported: false,
        };
    }

    if (isWindowInHostZenMode(window)) {
        // The window leaves zen for a normal size, not for its pre-zen placement, so
        // the leave event finds nothing to restore or focus.
        zenWindowPlacementByWindow.delete(window);
        const left = waitForHostZenModeState(window, false);
        if (process.platform === 'darwin' && window.isSimpleFullScreen()) {
            window.setSimpleFullScreen(false);
        }
        window.setFullScreen(false);
        await left;
    }
    if (!window.isDestroyed() && window.isMaximized()) {
        const unmaximized = waitForWindowStateEvent(window, 'unmaximize', () => !window.isMaximized());
        window.unmaximize();
        await unmaximized;
    }
    if (window.isDestroyed()) {
        return {
            fullScreen: false,
            maximized: false,
            supported: false,
        };
    }
    // The content area itself, not the window: its frame differs by
    // platform and by whether the window has been shown.
    if (contentSize !== undefined) {
        window.setContentSize(contentSize.width, contentSize.height, false);
    }
    return snapshotHostWindowStateForWindow(window);
}

export const hostMainBindings = {
    snapshotHostRasterBudgetForWindow: (context) => snapshotHostRasterBudgetForWindow(BrowserWindow.fromWebContents(context.sender)),
    snapshotHostMemoryPressureForWindow: (context) => snapshotHostMemoryPressureForWindow(BrowserWindow.fromWebContents(context.sender)),
    snapshotHostEnvironmentForWindow: (context) => snapshotHostEnvironmentForWindow(BrowserWindow.fromWebContents(context.sender)),
    showApplicationMenuForWindow: (context) => {
        const window = BrowserWindow.fromWebContents(context.sender);
        const menu = Menu.getApplicationMenu();
        if (!window || !menu || process.platform === 'darwin') {
            return false;
        }
        menu.popup({ window, x: 0, y: TITLE_BAR_HEIGHT });
        return true;
    },
    snapshotHostZenModeForWindow: (context) => snapshotHostZenModeForWindow(BrowserWindow.fromWebContents(context.sender)),
    setHostZenModeForWindow: (context, active) => setHostZenModeForWindow(BrowserWindow.fromWebContents(context.sender), active),
    restoreHostNormalWindowForWindow: (context, contentSize?: IHostWindowSize) =>
        restoreHostNormalWindowForWindow(BrowserWindow.fromWebContents(context.sender), contentSize),
    writeHostBugReportBundleForWindow: (context, bundle) => writeHostBugReportBundle(BrowserWindow.fromWebContents(context.sender), bundle),
} satisfies TFeatureMainBindings<typeof HOST_PLATFORM_FEATURE, Electron.IpcMainInvokeEvent>;

function broadcastHostEnvironmentForWindow(window: BrowserWindow) {
    if (window.isDestroyed()) {
        return;
    }
    const snapshot = snapshotHostEnvironmentForWindow(window);
    const state = getHostEnvironmentBroadcastState(window);
    if (state.lastSentSnapshot && areHostEnvironmentSnapshotsEqual(state.lastSentSnapshot, snapshot)) {
        return;
    }
    try {
        sendHostEvent(window.webContents, HOST_PLATFORM_FEATURE.eventChannels.onEnvironmentChange, snapshot);
        state.lastSentSnapshot = snapshot;
    } catch (error) {
        logger.warn('Failed to send host environment update', { error: getErrorMessage(error) });
    }
}

function areHostEnvironmentSnapshotsEqual(left: IHostEnvironmentSnapshot, right: IHostEnvironmentSnapshot) {
    return left.platform === right.platform && left.osScaleFactor === right.osScaleFactor;
}

function getHostEnvironmentBroadcastState(window: BrowserWindow) {
    let state = hostEnvironmentBroadcastStateByWindow.get(window);
    if (!state) {
        state = {
            timeout: null,
            lastSentSnapshot: null,
        };
        hostEnvironmentBroadcastStateByWindow.set(window, state);
    }
    return state;
}

function scheduleHostEnvironmentBroadcastForWindow(window: BrowserWindow) {
    if (window.isDestroyed()) {
        return;
    }
    const state = getHostEnvironmentBroadcastState(window);
    if (state.timeout) {
        return;
    }
    state.timeout = setTimeout(() => {
        state.timeout = null;
        broadcastHostEnvironmentForWindow(window);
    }, 0);
    state.timeout.unref();
}

function broadcastHostZenModeForWindow(window: BrowserWindow, snapshot = snapshotHostZenModeForWindow(window)) {
    if (window.isDestroyed()) {
        return;
    }

    try {
        sendHostEvent(window.webContents, HOST_PLATFORM_FEATURE.eventChannels.onZenModeChange, snapshot);
    } catch (error) {
        logger.warn('Failed to send host zen mode update', { error: getErrorMessage(error) });
    }
}

function broadcastHostEnvironmentToAllWindows() {
    for (const window of getAllRegisteredAppWindows()) {
        scheduleHostEnvironmentBroadcastForWindow(window);
    }
}

let displayWatcherInstalled = false;
let rasterBudgetRegistryWatcherInstalled = false;
let memoryPressureWatcherInstalled = false;

function ensureHostMemoryPressureWatcher() {
    if (!memoryPressureWatcherInstalled) {
        memoryPressureWatcherInstalled = true;
        onHostMemoryPressureChange((level) => {
            broadcastHostMemoryPressureToAllWindows(level);
        });
    }
    startHostMemoryPressureMonitor();
}

function ensureHostRasterBudgetRegistryWatcher() {
    if (rasterBudgetRegistryWatcherInstalled || typeof onAppWindowRegistryChange !== 'function') {
        return;
    }
    rasterBudgetRegistryWatcherInstalled = true;
    onAppWindowRegistryChange(() => {
        broadcastHostRasterBudgetToAllWindows();
    });
}

export function installHostEnvironmentDisplayWatcher() {
    ensureHostRasterBudgetRegistryWatcher();
    ensureHostMemoryPressureWatcher();
    if (displayWatcherInstalled) {
        return;
    }
    displayWatcherInstalled = true;

    const handleDisplayChange = () => {
        broadcastHostEnvironmentToAllWindows();
    };

    screen.on('display-metrics-changed', handleDisplayChange);
    screen.on('display-added', handleDisplayChange);
    screen.on('display-removed', handleDisplayChange);
}

export function attachHostEnvironmentToWindow(window: BrowserWindow) {
    ensureHostRasterBudgetRegistryWatcher();
    ensureHostMemoryPressureWatcher();
    const webContents = window.webContents;
    const handleMove = () => {
        scheduleHostEnvironmentBroadcastForWindow(window);
    };
    const handleDidFinishLoad = () => {
        if (!getAllRegisteredAppWindows().includes(window)) {
            return;
        }
        const snapshot = resolveCurrentHostRasterBudgetSnapshot();
        if (snapshot) {
            sendHostRasterBudgetToWindow(window, snapshot, { force: true });
        }
        const pressureLevel = getHostMemoryPressureLevel();
        if (pressureLevel !== null) {
            sendHostMemoryPressureToWindow(window, pressureLevel, { force: true });
        }
    };
    const handleZenModeChange = () => {
        const isManagedExit = zenExitInProgressByWindow.has(window);
        restoreZenWindowPlacement(window, { preservePlacement: isManagedExit });
        if (isWindowInHostZenMode(window)) {
            focusZenWindowContents(window);
        }

        if (!isManagedExit) {
            broadcastHostZenModeForWindow(window);
        }
    };
    const handleBeforeInputEvent = (event: Event, input: Input) => {
        if (
            input.type !== 'keyDown' ||
            input.key !== 'Escape' ||
            input.alt ||
            input.control ||
            input.meta ||
            input.shift ||
            !window.isFocused() ||
            !isWindowInHostZenMode(window)
        ) {
            return;
        }

        event.preventDefault();
        void setHostZenModeForWindow(window, false).catch((error: unknown) => {
            logger.warn('Failed to exit zen mode from Escape key', { error: getErrorMessage(error) });
        });
    };

    window.on('move', handleMove);
    window.on('moved', handleMove);
    window.on('enter-full-screen', handleZenModeChange);
    window.on('leave-full-screen', handleZenModeChange);
    const handleInputEvent = (_event: Event, input: { type: string }) => {
        const boundary = input.type === 'gestureScrollBegin' ? 'begin' : input.type === 'gestureScrollEnd' ? 'end' : null;
        if (boundary !== null && !webContents.isDestroyed()) {
            sendHostEvent(webContents, HOST_PLATFORM_FEATURE.eventChannels.onWheelScrollSequenceChange, boundary);
        }
    };

    webContents.on('did-finish-load', handleDidFinishLoad);
    webContents.on('before-input-event', handleBeforeInputEvent);
    webContents.on('input-event', handleInputEvent);
    onWindowClosed(window, () => {
        const hostEnvironmentBroadcastState = hostEnvironmentBroadcastStateByWindow.get(window);
        if (hostEnvironmentBroadcastState?.timeout) {
            clearTimeout(hostEnvironmentBroadcastState.timeout);
        }
        hostEnvironmentBroadcastStateByWindow.delete(window);
        lastSentRasterBudgetByWindow.delete(window);
        lastSentMemoryPressureByWindow.delete(window);
        window.removeListener('move', handleMove);
        window.removeListener('moved', handleMove);
        window.removeListener('enter-full-screen', handleZenModeChange);
        window.removeListener('leave-full-screen', handleZenModeChange);
        if (typeof webContents.isDestroyed !== 'function' || !webContents.isDestroyed()) {
            webContents.removeListener('did-finish-load', handleDidFinishLoad);
            webContents.removeListener('before-input-event', handleBeforeInputEvent);
            webContents.removeListener('input-event', handleInputEvent);
        }
        zenWindowPlacementByWindow.delete(window);
        zenExitInProgressByWindow.delete(window);
    });
}
