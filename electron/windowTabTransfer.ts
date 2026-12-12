import type { WebContents } from 'electron';
import { randomUUID } from 'crypto';
import { remove } from 'es-toolkit/array';
import { clamp } from 'es-toolkit/math';
import type {
    IWindowTabIncomingTransfer,
    IWindowTabTransferAck,
    IWindowTabTransferRequest,
    IWindowTabTransferResult,
} from '@contracts/windowTabs';
import { WINDOW_TABS_PLATFORM_FEATURE } from '@contracts/windowTabsPlatformFeature';
import { createAppWindow } from '@electron/window';
import { getWindowByIdFromRegistry } from '@electron/window/registry';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import {
    commitWorkingCopyTransferAccess,
    grantWorkingCopyTransferAccess,
    revokeWorkingCopyTransferAccess,
} from '@electron/file-access/documentStore';
import { allowOpenPath, removeAllowedOpenPath, requireOpenPath } from '@electron/file-access/openPathCapabilities';

const logger = createLogger('windowTabTransfer');
const DEFAULT_TRANSFER_TIMEOUT_MS = 12_000;
const MAX_TRANSFER_TIMEOUT_MS = 60_000;
const MAX_PENDING_TRANSFERS_PER_TARGET_WINDOW = 32;
const MAX_PENDING_TRANSFERS_PER_SOURCE_WINDOW = 64;

interface ITransferTargetWindow {
    id: number;
    isDestroyed: () => boolean;
    webContents: {
        id: number;
        isDestroyed: () => boolean;
        on?: WebContents['on'];
        off?: WebContents['off'];
        removeListener?: WebContents['removeListener'];
        send: (channel: string, ...args: unknown[]) => void;
    };
}

interface IWindowTabTransferBrokerDeps {
    createTargetWindow: () => Promise<ITransferTargetWindow>;
    getWindowById: (windowId: number) => ITransferTargetWindow | null;
    setTimer: (callback: () => void, ms: number) => ReturnType<typeof setTimeout>;
    clearTimer: (handle: ReturnType<typeof setTimeout>) => void;
    preparePdfSnapshotTransfer?: (snapshotPath: string, sourceWindowId: number, targetWindowId: number) => number | false;
    commitPdfSnapshotTransfer?: (snapshotPath: string, sourceWindowId: number, targetWindowId: number, registrationId: number) => boolean;
    revokePdfSnapshotTransfer?: (snapshotPath: string, sourceWindowId: number, targetWindowId: number, registrationId: number) => void;
}

interface IPendingTransfer {
    transferId: string;
    sourceWindowId: number;
    sourceOwnerId: number;
    targetWindowId: number;
    targetOwnerId: number;
    resolve: (result: IWindowTabTransferResult) => void;
    decide?: (committed: boolean) => void;
    timeoutMs: number;
    timeoutHandle: ReturnType<typeof setTimeout>;
    payload: IWindowTabIncomingTransfer;
    pdfSnapshotPath?: string;
    pdfSnapshotRegistrationId?: number;
    djvuTargetGrantPath?: string;
}

function holdsOpenPath(path: string, ownerId: number) {
    try {
        return requireOpenPath(path, ownerId);
    } catch {
        return null;
    }
}

function normalizeTimeout(timeoutMs: number | undefined) {
    if (typeof timeoutMs !== 'number' || !Number.isFinite(timeoutMs) || timeoutMs <= 0) {
        return DEFAULT_TRANSFER_TIMEOUT_MS;
    }
    return clamp(Math.floor(timeoutMs), 1, MAX_TRANSFER_TIMEOUT_MS);
}

export class WindowTabTransferBroker {
    private readonly pendingTransfers = new Map<string, IPendingTransfer>();

    private readonly queuedTransfersByWindow = new Map<number, string[]>();

    private readonly readyWindowIds = new Set<number>();

    private readonly deps: IWindowTabTransferBrokerDeps;

    constructor(deps: IWindowTabTransferBrokerDeps) {
        this.deps = deps;
    }

    async requestTransfer(
        sourceWindowId: number,
        request: IWindowTabTransferRequest,
        sourceOwnerId = sourceWindowId,
    ): Promise<IWindowTabTransferResult> {
        const targetWindow = await this.resolveTargetWindow(request);
        const targetWindowId = targetWindow?.id ?? (request.target.kind === 'window' ? request.target.windowId : -1);

        if (!targetWindow || targetWindow.isDestroyed() || targetWindow.webContents.isDestroyed()) {
            return {
                transferId: '',
                success: false,
                targetWindowId,
                error: 'Target window is not available.',
            };
        }

        if (!this.canAdmitTransfer(sourceWindowId, targetWindow.id)) {
            return {
                transferId: '',
                success: false,
                targetWindowId,
                error: 'Too many pending tab transfers.',
            };
        }

        const pdfSnapshotPath = request.payload.kind === 'pdfSnapshot' ? request.payload.snapshotPath : undefined;
        const targetOwnerId = targetWindow.webContents.id;
        let pdfSnapshotRegistrationId: number | undefined;
        if (pdfSnapshotPath && this.deps.preparePdfSnapshotTransfer) {
            const registrationId = this.deps.preparePdfSnapshotTransfer(pdfSnapshotPath, sourceOwnerId, targetOwnerId);
            if (registrationId === false || !Number.isInteger(registrationId) || registrationId <= 0) {
                return {
                    transferId: '',
                    success: false,
                    targetWindowId: targetWindow.id,
                    error: 'PDF snapshot is not available to the source window.',
                };
            }
            pdfSnapshotRegistrationId = registrationId;
        }
        // The target reopens a moved DjVu natively, under its own open-path
        // grant. Only a path the source already holds is passed on.
        let djvuTargetGrantPath: string | undefined;
        if (request.payload.kind === 'djvu') {
            const djvuPath = holdsOpenPath(request.payload.sourcePath, sourceOwnerId);
            if (!djvuPath) {
                return {
                    transferId: '',
                    success: false,
                    targetWindowId: targetWindow.id,
                    error: 'DjVu file is not available to the source window.',
                };
            }
            if (!holdsOpenPath(djvuPath, targetOwnerId)) {
                djvuTargetGrantPath = allowOpenPath(djvuPath, targetWindow.webContents as WebContents) ?? undefined;
            }
        }

        const transferId = randomUUID();
        const payload: IWindowTabIncomingTransfer = {
            transferId,
            sourceWindowId,
            targetWindowId: targetWindow.id,
            tab: request.tab,
            payload: request.payload,
            ...(request.session === undefined ? {} : { session: request.session }),
        };

        return new Promise<IWindowTabTransferResult>((resolve) => {
            const timeoutMs = normalizeTimeout(request.timeoutMs);
            this.pendingTransfers.set(transferId, {
                transferId,
                sourceWindowId,
                sourceOwnerId,
                targetWindowId: targetWindow.id,
                targetOwnerId,
                resolve,
                timeoutMs,
                timeoutHandle: this.armTransferTimer(
                    transferId,
                    timeoutMs,
                    'Transfer timed out while waiting for the target window to become ready.',
                ),
                payload,
                ...(pdfSnapshotPath ? { pdfSnapshotPath } : {}),
                ...(pdfSnapshotRegistrationId === undefined ? {} : { pdfSnapshotRegistrationId }),
                ...(djvuTargetGrantPath ? { djvuTargetGrantPath } : {}),
            });

            if (this.readyWindowIds.has(targetWindow.id)) {
                this.dispatchTransfer(transferId);
                return;
            }

            const queued = this.queuedTransfersByWindow.get(targetWindow.id) ?? [];
            queued.push(transferId);
            this.queuedTransfersByWindow.set(targetWindow.id, queued);
        });
    }

    acknowledgeTransfer(windowId: number, ack: IWindowTabTransferAck) {
        const pending = this.pendingTransfers.get(ack.transferId);
        if (!pending) {
            return false;
        }

        if (pending.sourceWindowId === windowId && pending.decide) {
            this.finishTransfer(ack.transferId, {
                success: ack.success,
                ...(ack.error ? { error: ack.error } : {}),
            });
            return true;
        }
        if (pending.targetWindowId !== windowId || pending.decide) {
            logger.warn('Ignoring transfer ack from unexpected window', {
                windowId,
                transferId: ack.transferId,
            });
            return false;
        }

        let success = ack.success;
        let error = ack.error;
        if (success && pending.pdfSnapshotPath && this.deps.commitPdfSnapshotTransfer) {
            success = this.deps.commitPdfSnapshotTransfer(
                pending.pdfSnapshotPath,
                pending.sourceOwnerId,
                pending.targetOwnerId,
                pending.pdfSnapshotRegistrationId!,
            );
            if (!success) {
                error = 'PDF snapshot ownership commit was rejected.';
            }
        }
        if (success) {
            this.deps.clearTimer(pending.timeoutHandle);
            pending.timeoutHandle = this.armTransferTimer(
                ack.transferId,
                pending.timeoutMs,
                'Transfer timed out while waiting for the source window decision.',
            );
            const decision = new Promise<boolean>((resolve) => {
                pending.decide = resolve;
            });
            // Restoration lends the target its provisional copy. Only the source,
            // after validating and finalizing under its lease, commits this decision.
            pending.resolve({
                transferId: ack.transferId,
                success: true,
                targetWindowId: pending.targetWindowId,
            });
            return decision;
        }
        this.finishTransfer(ack.transferId, {
            success,
            ...(success ? {} : { error: error ?? 'Target renderer failed to restore transferred tab.' }),
        });
        return !ack.success || success;
    }

    markWindowReady(windowId: number) {
        this.readyWindowIds.add(windowId);

        const queued = this.queuedTransfersByWindow.get(windowId);
        if (!queued || queued.length === 0) {
            return;
        }

        this.queuedTransfersByWindow.delete(windowId);
        for (const transferId of queued) {
            this.dispatchTransfer(transferId);
        }
    }

    markWindowNotReady(windowId: number) {
        this.readyWindowIds.delete(windowId);
        this.finishTransfersForTargetWindow(windowId, 'Target window became unavailable before transfer acknowledgement.');
        this.finishTransfersForSourceWindow(windowId, 'Source window became unavailable before transfer completion.');
    }

    markWindowClosed(windowId: number) {
        this.readyWindowIds.delete(windowId);

        const queued = this.queuedTransfersByWindow.get(windowId) ?? [];
        this.queuedTransfersByWindow.delete(windowId);

        for (const transferId of queued) {
            this.finishTransfer(transferId, {
                success: false,
                error: 'Target window closed before transfer delivery.',
            });
        }

        const pendingForWindow = Array.from(this.pendingTransfers.values())
            .filter((transfer) => transfer.targetWindowId === windowId)
            .map((transfer) => transfer.transferId);

        for (const transferId of pendingForWindow) {
            this.finishTransfer(transferId, {
                success: false,
                error: 'Target window closed before transfer acknowledgement.',
            });
        }

        this.finishTransfersForSourceWindow(windowId, 'Source window closed before transfer completion.');
    }

    private async resolveTargetWindow(request: IWindowTabTransferRequest) {
        if (request.target.kind === 'new-window') {
            return this.deps.createTargetWindow();
        }

        return this.deps.getWindowById(request.target.windowId);
    }

    private canAdmitTransfer(sourceWindowId: number, targetWindowId: number) {
        let pendingForSourceWindow = 0;
        let pendingForTargetWindow = 0;
        for (const pending of this.pendingTransfers.values()) {
            if (pending.sourceWindowId === sourceWindowId) {
                pendingForSourceWindow += 1;
            }
            if (pending.targetWindowId === targetWindowId) {
                pendingForTargetWindow += 1;
            }
        }

        return (
            pendingForSourceWindow < MAX_PENDING_TRANSFERS_PER_SOURCE_WINDOW &&
            pendingForTargetWindow < MAX_PENDING_TRANSFERS_PER_TARGET_WINDOW
        );
    }

    private dispatchTransfer(transferId: string) {
        const pending = this.pendingTransfers.get(transferId);
        if (!pending) {
            return;
        }

        const targetWindow = this.deps.getWindowById(pending.targetWindowId);
        if (!targetWindow || targetWindow.isDestroyed() || targetWindow.webContents.isDestroyed()) {
            this.finishTransfer(transferId, {
                success: false,
                error: 'Target window is not available.',
            });
            return;
        }

        // The acknowledgement deadline covers the target's restore, so it
        // starts at delivery. A new window's renderer startup happens before
        // this point and is bounded by its own readiness deadline above.
        this.deps.clearTimer(pending.timeoutHandle);
        pending.timeoutHandle = this.armTransferTimer(
            transferId,
            pending.timeoutMs,
            'Transfer timed out while waiting for target acknowledgement.',
        );

        try {
            targetWindow.webContents.send(WINDOW_TABS_PLATFORM_FEATURE.eventChannels.onIncomingTransfer, pending.payload);
        } catch (error) {
            this.finishTransfer(transferId, {
                success: false,
                error: `Failed to deliver transfer to target renderer: ${getErrorMessage(error)}`,
            });
        }
    }

    private armTransferTimer(transferId: string, timeoutMs: number, error: string) {
        return this.deps.setTimer(() => {
            this.finishTransfer(transferId, {
                success: false,
                error,
            });
        }, timeoutMs);
    }

    private finishTransfersForSourceWindow(windowId: number, error: string) {
        const pendingForSourceWindow = Array.from(this.pendingTransfers.values())
            .filter((transfer) => transfer.sourceWindowId === windowId)
            .map((transfer) => transfer.transferId);

        for (const transferId of pendingForSourceWindow) {
            this.finishTransfer(transferId, {
                success: false,
                error,
            });
        }
    }

    private finishTransfersForTargetWindow(windowId: number, error: string) {
        const pendingForTargetWindow = Array.from(this.pendingTransfers.values())
            .filter((transfer) => transfer.targetWindowId === windowId)
            .map((transfer) => transfer.transferId);

        for (const transferId of pendingForTargetWindow) {
            this.finishTransfer(transferId, {
                success: false,
                error,
            });
        }
    }

    private finishTransfer(
        transferId: string,
        result: {
            success: boolean;
            error?: string;
        },
    ) {
        const pending = this.pendingTransfers.get(transferId);
        if (!pending) {
            return;
        }

        this.pendingTransfers.delete(transferId);
        this.removeQueuedTransferReference(pending.targetWindowId, transferId);
        this.deps.clearTimer(pending.timeoutHandle);
        if (!result.success && pending.pdfSnapshotPath) {
            this.deps.revokePdfSnapshotTransfer?.(
                pending.pdfSnapshotPath,
                pending.sourceOwnerId,
                pending.targetOwnerId,
                pending.pdfSnapshotRegistrationId!,
            );
        }
        if (!result.success && pending.djvuTargetGrantPath) {
            removeAllowedOpenPath(pending.djvuTargetGrantPath, pending.targetOwnerId);
        }

        pending.decide?.(result.success);
        pending.resolve({
            transferId,
            success: result.success,
            targetWindowId: pending.targetWindowId,
            ...(result.error ? { error: result.error } : {}),
        });
    }

    private removeQueuedTransferReference(windowId: number, transferId: string) {
        const queued = this.queuedTransfersByWindow.get(windowId);
        if (!queued) {
            return;
        }

        remove(queued, (candidate) => candidate === transferId);
        if (queued.length === 0) {
            this.queuedTransfersByWindow.delete(windowId);
            return;
        }
    }
}

const browserWindowTransferBroker = new WindowTabTransferBroker({
    createTargetWindow: async () => createAppWindow(),
    getWindowById: getWindowByIdFromRegistry,
    setTimer: (callback, ms) => setTimeout(callback, ms),
    clearTimer: (handle) => clearTimeout(handle),
    preparePdfSnapshotTransfer: grantWorkingCopyTransferAccess,
    commitPdfSnapshotTransfer: commitWorkingCopyTransferAccess,
    revokePdfSnapshotTransfer: revokeWorkingCopyTransferAccess,
});

export function requestWindowTabTransfer(sourceWindowId: number, request: IWindowTabTransferRequest, sourceOwnerId?: number) {
    return browserWindowTransferBroker.requestTransfer(sourceWindowId, request, sourceOwnerId);
}

export function acknowledgeWindowTabTransfer(windowId: number, ack: IWindowTabTransferAck) {
    return browserWindowTransferBroker.acknowledgeTransfer(windowId, ack);
}

export function markWindowTabTransferReady(windowId: number) {
    browserWindowTransferBroker.markWindowReady(windowId);
}

export function markWindowTabTransferNotReady(windowId: number) {
    browserWindowTransferBroker.markWindowNotReady(windowId);
}

export function markWindowTabTransferWindowClosed(windowId: number) {
    browserWindowTransferBroker.markWindowClosed(windowId);
}
