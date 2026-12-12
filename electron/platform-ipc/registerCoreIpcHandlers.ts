import { BrowserWindow } from 'electron';
import { countBy, sortBy } from 'es-toolkit/array';
import type { IWindowTabTargetWindow } from '@contracts/windowTabs';
import type { TDocumentRef } from '@contracts/documentRef';
import {
    decodeRendererStartupPhase,
    WINDOW_TABS_PLATFORM_FEATURE,
    type IWindowTabsInvokeMap,
    type TRendererReportedStartupPhase,
} from '@contracts/windowTabsPlatformFeature';
import { SYSTEM_PLATFORM_FEATURE, type ISystemInvokeMap } from '@contracts/systemPlatformFeature';
import type { TFeatureMainBindings } from '@contracts/platformFeature';
import { acquireRendererHeavyWork, releaseRendererHeavyWork } from '@electron/resources/rendererHeavyWork';
import { te } from '@electron/te';
import { acknowledgeWindowTabTransfer, requestWindowTabTransfer } from '@electron/windowTabTransfer';
import { getAllRegisteredAppWindows } from '@electron/window/registry';
import { registerRendererLogBridge } from '@electron/platform-ipc/rendererLogBridge';
import { isTrustedWebContentsSender } from '@electron/platform-ipc/trustedIpcSender';
import {
    createValidatedIpcMainEventRegistrar,
    createValidatedIpcMainRegistrar,
    registerPlatformFeatureHandlers,
} from '@electron/platform-ipc/validatedIpcRegistrar';
import { CORE_IPC_CHANNELS, CORE_IPC_SEND_CHANNELS, decodeIpcInvokeCancelPayload } from '@electron/platform-ipc/coreContract';
import { cancelIpcInvoke } from '@electron/platform-ipc/ipcInvokeCancellation';
import type { IRawIpcRegistrationAudit } from '@electron/platform-ipc/rawIpcRegistration';
import {
    acknowledgeWorkspaceCheckpoint,
    claimWorkspaceCheckpoint,
    discardWorkspaceCheckpoint,
    resumeWorkspaceCheckpoint,
    saveWorkspaceCheckpoint,
    setWorkspaceDocumentDrafts,
} from '@electron/workspaceCheckpointStore';
import { allowOpenPaths } from '@electron/file-access/openPathCapabilities';
import { runtimeConfig } from '@electron/runtimeConfig';
import { activateApplicationMenuItem, decodeApplicationMenuItemQuery, type TApplicationMenuItemQuery } from '@electron/menu';

export interface ICoreIpcHandlerOptions {
    onRendererReady?: (event: Electron.IpcMainEvent, phase: TRendererReportedStartupPhase) => void;
    onWorkspaceCheckpointClaimed?: () => void | Promise<void>;
    claimPendingExternalOpenPaths?: (sender: Electron.WebContents) => Promise<TDocumentRef[]>;
    acknowledgePendingExternalOpenPaths?: (sender: Electron.WebContents, failedPaths: TDocumentRef[]) => void;
    rawIpcRegistrationAudit?: IRawIpcRegistrationAudit;
    requestGracefulQuit?: () => void;
}

const CORE_RAW_EVENT_CHANNEL_SET = new Set<string>([
    CORE_IPC_CHANNELS.rendererReady,
    CORE_IPC_SEND_CHANNELS.ipcInvokeCanceled,
    CORE_IPC_SEND_CHANNELS.rendererLog,
    CORE_IPC_SEND_CHANNELS.windowCloseResponse,
]);

function buildTabTransferTargetLabels(sourceWindowId: number): IWindowTabTargetWindow[] {
    const otherWindows = sortBy(
        getAllRegisteredAppWindows().filter((window) => window.id !== sourceWindowId),
        [(window) => window.id],
    );
    const titleCountByLabel = countBy(otherWindows, (window) => (window.getTitle() || te('app.title')).trim() || te('app.title'));

    return otherWindows.map((window) => {
        const title = (window.getTitle() || te('app.title')).trim() || te('app.title');
        const duplicateCount = titleCountByLabel[title] ?? 0;
        return {
            windowId: window.id,
            label: duplicateCount > 1 ? `${title} (${window.id})` : title,
        };
    });
}

function assertAutomationCheckpointReset() {
    if (!runtimeConfig.automationUserDataDir || !runtimeConfig.automationSessionName) {
        throw new Error('Workspace checkpoint reset is available only to isolated automation sessions');
    }
}

function registerAutomationHandlers(ipcMain: Electron.IpcMain, requestGracefulQuit: (() => void) | undefined) {
    const channel = CORE_IPC_CHANNELS.activateMenuItemForAutomation;
    const quitChannel = CORE_IPC_CHANNELS.quitForAutomation;
    const registrar = createValidatedIpcMainRegistrar(ipcMain, {
        allowedChannels: new Set([channel, quitChannel]),
        argumentValidation: { noArgumentChannels: new Set([quitChannel]) },
        codecs: { [channel]: { decodeArgs: (args) => [decodeApplicationMenuItemQuery(args[0])] } },
    });
    // Electron sends the reply once this handler's promise settles, which is
    // before an immediate runs. The item runs after it, so one that closes the
    // window or quits cannot take the renderer away before the caller hears it ran.
    registrar.handle(channel, (_event, query: TApplicationMenuItemQuery) => activateApplicationMenuItem(query, (run) => setImmediate(run)));
    // A session owner's stop skips the close decision a person's Quit asks
    // for; the shutdown save flush keeps unsaved documents for recovery.
    registrar.handle(quitChannel, () => requestGracefulQuit?.());
}

export function registerCoreIpcHandlers(ipcMain: Electron.IpcMain, options: ICoreIpcHandlerOptions) {
    const windowTabsRegistrar = createValidatedIpcMainRegistrar<IWindowTabsInvokeMap>(ipcMain, {
        allowedChannels: WINDOW_TABS_PLATFORM_FEATURE.invokeChannelSet,
        codecs: WINDOW_TABS_PLATFORM_FEATURE.ipcCodecs,
    });
    const eventRegistrar = createValidatedIpcMainEventRegistrar(ipcMain, { allowedChannels: CORE_RAW_EVENT_CHANNEL_SET });
    registerRendererLogBridge({
        isTrustedSender: isTrustedWebContentsSender,
        registerListener: (channel, handler) => {
            const register = () =>
                eventRegistrar.on(channel, (event, payload) => {
                    handler(event, payload as Parameters<typeof handler>[1]);
                });
            if (options.rawIpcRegistrationAudit) {
                options.rawIpcRegistrationAudit.register('renderer-log', register);
            } else {
                register();
            }
        },
    });
    if (runtimeConfig.automationRendererHooksEnabled) {
        registerAutomationHandlers(ipcMain, options.requestGracefulQuit);
    }
    eventRegistrar.on(CORE_IPC_CHANNELS.rendererReady, (event, payload) => {
        const phase = decodeRendererStartupPhase(payload);
        if (phase) {
            options.onRendererReady?.(event, phase);
        }
    });
    eventRegistrar.on(CORE_IPC_SEND_CHANNELS.ipcInvokeCanceled, (event, payload) => {
        const decoded = decodeIpcInvokeCancelPayload(payload);
        if (decoded !== null) {
            cancelIpcInvoke(event.sender, decoded.requestId, undefined, { timedOut: decoded.kind === 'timeout' });
        }
    });

    const bindings: TFeatureMainBindings<typeof WINDOW_TABS_PLATFORM_FEATURE, Electron.IpcMainInvokeEvent> = {
        claimPendingExternalOpenPaths: ({ sender }) => options.claimPendingExternalOpenPaths?.(sender) ?? [],
        acknowledgePendingExternalOpenPaths: ({ sender }, failedPaths) => {
            options.acknowledgePendingExternalOpenPaths?.(sender, failedPaths);
        },
        saveWorkspaceCheckpoint: ({ sender, senderId }, checkpoint) => saveWorkspaceCheckpoint(checkpoint, senderId, sender),
        setWorkspaceDocumentDrafts: ({ senderId }, drafts) => setWorkspaceDocumentDrafts(drafts, senderId),
        discardWorkspaceCheckpoint: async ({ sender, senderId }) => {
            assertAutomationCheckpointReset();
            return discardWorkspaceCheckpoint(senderId, sender);
        },
        resumeWorkspaceCheckpoint: ({ sender, senderId }, discardToken) => {
            assertAutomationCheckpointReset();
            resumeWorkspaceCheckpoint(senderId, discardToken, sender);
        },
        claimWorkspaceCheckpoint: async ({ sender, senderId }) => {
            let hasMoreRecoverable = false;
            let failed = false;
            try {
                const checkpoint = await claimWorkspaceCheckpoint(senderId, sender, () => {
                    hasMoreRecoverable = true;
                });
                if (checkpoint) {
                    allowOpenPaths(
                        checkpoint.tabs.flatMap((tab) =>
                            [tab.sourceRef, tab.workingCopyRef].filter((path): path is TDocumentRef => path !== null),
                        ),
                        sender,
                    );
                }
                return checkpoint;
            } catch (error) {
                failed = true;
                throw error;
            } finally {
                if (hasMoreRecoverable) {
                    if (failed) {
                        try {
                            await options.onWorkspaceCheckpointClaimed?.();
                        } catch {
                            // Preserve the original claim rejection when recovery window scheduling also fails.
                        }
                    } else {
                        await options.onWorkspaceCheckpointClaimed?.();
                    }
                }
            }
        },
        acknowledgeWorkspaceCheckpoint: async ({ sender, senderId }) => {
            await acknowledgeWorkspaceCheckpoint(senderId, sender);
        },
        requestWindowTabTransfer: async ({ sender }, request) => {
            const sourceWindow = BrowserWindow.fromWebContents(sender);
            if (!sourceWindow) {
                return {
                    transferId: '',
                    success: false,
                    targetWindowId: request.target.kind === 'window' ? request.target.windowId : -1,
                    error: 'Source window is not available.',
                };
            }
            return requestWindowTabTransfer(sourceWindow.id, request, sender.id);
        },
        acknowledgeWindowTabTransfer: ({ sender }, ack) => {
            const window = BrowserWindow.fromWebContents(sender);
            return window ? acknowledgeWindowTabTransfer(window.id, ack) : false;
        },
        listWindowTabTargets: ({ sender }): IWindowTabTargetWindow[] => {
            const sourceWindow = BrowserWindow.fromWebContents(sender);
            return sourceWindow ? buildTabTransferTargetLabels(sourceWindow.id) : [];
        },
        closeCurrentWindow: ({ sender }) => {
            const window = BrowserWindow.fromWebContents(sender);
            if (!window || window.isDestroyed()) {
                return false;
            }
            window.close();
            return true;
        },
    };
    const systemRegistrar = createValidatedIpcMainRegistrar<ISystemInvokeMap>(ipcMain, {
        allowedChannels: SYSTEM_PLATFORM_FEATURE.invokeChannelSet,
        codecs: SYSTEM_PLATFORM_FEATURE.ipcCodecs,
    });
    const systemBindings: TFeatureMainBindings<typeof SYSTEM_PLATFORM_FEATURE, Electron.IpcMainInvokeEvent> = {
        acquireRendererHeavyWork: ({ sender, senderFrame }, request) => acquireRendererHeavyWork(sender, request, { senderFrame }),
        releaseRendererHeavyWork: ({ sender, senderFrame }, request) => releaseRendererHeavyWork(sender, request, { senderFrame }),
    };
    registerPlatformFeatureHandlers(systemRegistrar as never, SYSTEM_PLATFORM_FEATURE, systemBindings);
    registerPlatformFeatureHandlers(windowTabsRegistrar as never, WINDOW_TABS_PLATFORM_FEATURE, bindings);
}
