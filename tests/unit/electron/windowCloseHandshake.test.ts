import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IpcMainEvent } from 'electron';
import { CORE_IPC_EVENT_CHANNELS, CORE_IPC_SEND_CHANNELS } from '@electron/platform-ipc/coreContract';
import {
    attachNativeWindowCloseHandshake,
    AUTOMATION_WINDOW_CLOSE_HANDSHAKE_TIMEOUT_ENV,
    NATIVE_WINDOW_CLOSE_HANDSHAKE_TIMEOUT_MS,
    resolveNativeWindowCloseHandshakeTimeoutMs,
} from '@electron/window/windowCloseHandshake';
import {
    AUTOMATION_STARTUP_OPEN_VISUAL_READY_TIMEOUT_KEY,
    resolveStartupOpenVisualReadyTimeoutMs,
    STARTUP_OPEN_VISUAL_READY_TIMEOUT_MS,
} from '@app/modules/workspace-shell/composables/useWorkspaceStartupReadiness';
import { createRawIpcRegistrationAudit } from '@electron/platform-ipc/rawIpcRegistration';

const resources = vi.hoisted(() => ({
    copies: new Map<string, { ownerWebContentsId: number }>(),
    recovery: new Set<number>(),
    discard: vi.fn(async (owner: number) => {
        resources.recovery.delete(owner);
        return `discard-${owner}`;
    }),
}));
vi.mock('@electron/workspaceCheckpointStore', () => ({ discardWorkspaceCheckpoint: resources.discard }));
vi.mock('@electron/file-access/documentStore', () => ({
    openDocuments: resources.copies,
    cleanupWorkingCopy: async (path: string, owner: number) => {
        if (resources.copies.get(path)?.ownerWebContentsId === owner) {
            resources.copies.delete(path);
        }
    },
}));

type TResponseHandler = (event: IpcMainEvent, payload: unknown) => void;
interface ITestIpcMain {
    on(channel: string, handler: TResponseHandler): ITestIpcMain;
    removeListener(channel: string, handler: TResponseHandler): ITestIpcMain;
}
function createHarness(
    options: {
        shouldBypass?: () => boolean;
        timeoutMs?: number;
    } = {},
) {
    const windowHandlers = new Map<string, Array<(...args: unknown[]) => void>>();
    const responseHandlers = new Set<TResponseHandler>();
    const webContentsHandlers = new Map<string, Set<(...args: unknown[]) => void>>();
    const webContents = {
        id: 7,
        isDestroyed: vi.fn(() => false),
        send: vi.fn(),
        on(event: string, handler: (...args: unknown[]) => void) {
            const handlers = webContentsHandlers.get(event) ?? new Set();
            handlers.add(handler);
            webContentsHandlers.set(event, handlers);
            return webContents;
        },
        removeListener(event: string, handler: (...args: unknown[]) => void) {
            webContentsHandlers.get(event)?.delete(handler);
            return webContents;
        },
    };
    function emitWebContentsEvent(event: string, ...args: unknown[]) {
        for (const handler of [...(webContentsHandlers.get(event) ?? [])]) {
            handler(...args);
        }
    }
    const logger = { warn: vi.fn() };
    const rawIpcRegistrationAudit = createRawIpcRegistrationAudit();

    const window = {
        id: 7,
        webContents,
        isDestroyed: vi.fn(() => false),
        on(event: string, handler: (...args: unknown[]) => void) {
            const handlers = windowHandlers.get(event) ?? [];
            handlers.push(handler);
            windowHandlers.set(event, handlers);
            return window;
        },
        once(event: string, handler: (...args: unknown[]) => void) {
            const wrapped = (...args: unknown[]) => {
                removeWindowHandler(event, wrapped);
                handler(...args);
            };
            const handlers = windowHandlers.get(event) ?? [];
            handlers.push(wrapped);
            windowHandlers.set(event, handlers);
            return window;
        },
        close: vi.fn(() => {
            const event = {
                defaultPrevented: false,
                preventDefault: vi.fn(() => {
                    event.defaultPrevented = true;
                }),
            };
            emitWindowEvent('close', event);
            if (!event.defaultPrevented) {
                emitWebContentsEvent('destroyed');
                emitWindowEvent('closed');
            }
        }),
    };

    function removeWindowHandler(event: string, handler: (...args: unknown[]) => void) {
        const handlers = windowHandlers.get(event) ?? [];
        windowHandlers.set(
            event,
            handlers.filter((candidate) => candidate !== handler),
        );
    }

    function emitWindowEvent(event: string, ...args: unknown[]) {
        for (const handler of [...(windowHandlers.get(event) ?? [])]) {
            handler(...args);
        }
    }

    const localIpcMain = {} as ITestIpcMain;
    localIpcMain.on = vi.fn((channel: string, handler: TResponseHandler): ITestIpcMain => {
        if (channel === CORE_IPC_SEND_CHANNELS.windowCloseResponse) {
            responseHandlers.add(handler);
        }
        return localIpcMain;
    });
    localIpcMain.removeListener = vi.fn((channel: string, handler: TResponseHandler): ITestIpcMain => {
        if (channel === CORE_IPC_SEND_CHANNELS.windowCloseResponse) {
            responseHandlers.delete(handler);
        }
        return localIpcMain;
    });

    const cleanup = attachNativeWindowCloseHandshake(window as never, {
        createRequestId: (() => {
            let nextId = 0;
            return () => `close-request-${++nextId}`;
        })(),
        ipcMain: localIpcMain as never,
        logger,
        rawIpcRegistrationAudit,
        ...(options.shouldBypass ? { shouldBypass: options.shouldBypass } : {}),
        ...(options.timeoutMs === undefined ? {} : { timeoutMs: options.timeoutMs }),
    });

    return {
        cleanup,
        emitResponse(payload: unknown, sender: unknown = webContents) {
            for (const handler of [...responseHandlers]) {
                handler({ sender } as never, payload);
            }
        },
        emitWebContentsEvent,
        emitWindowEvent,
        ipcMain: localIpcMain,
        webContentsHandlers,
        logger,
        webContents,
        window,
    };
}

describe('native window close handshake', () => {
    beforeEach(() => {
        vi.useRealTimers();
        resources.copies.clear();
        resources.recovery.clear();
        resources.discard.mockReset().mockImplementation(async (owner) => {
            resources.recovery.delete(owner);
            return `discard-${owner}`;
        });
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it.each(['save', 'discard'] as const)('retires only the actually closed owner after %s and checkpoint retirement', async (decision) => {
        const harness = createHarness();
        resources.recovery.add(7);
        resources.recovery.add(8);
        resources.copies.set('current-A', { ownerWebContentsId: 7 });
        resources.copies.set('history-A', { ownerWebContentsId: 7 });
        resources.copies.set('current-B', { ownerWebContentsId: 8 });
        resources.copies.set('transferred', { ownerWebContentsId: 7 });
        harness.window.on('closed', () => resources.copies.set('transferred', { ownerWebContentsId: 8 }));
        const retirement = Promise.withResolvers<string>();
        resources.discard.mockImplementationOnce(async (owner) => {
            await retirement.promise;
            resources.recovery.delete(owner);
            return 'retired';
        });
        harness.emitWindowEvent('close', { preventDefault: vi.fn() });
        harness.emitResponse({
            requestId: 'close-request-1',
            decision,
        });
        expect([...resources.copies.keys()]).toEqual(['current-A', 'history-A', 'current-B', 'transferred']);
        expect(resources.recovery.has(7)).toBe(true);
        retirement.resolve('retired');
        await vi.waitFor(() => expect([...resources.copies.keys()]).toEqual(['current-B', 'transferred']));
        expect([...resources.recovery]).toEqual([8]);
    });

    it('retains bytes and recovery evidence if checkpoint retirement fails', async () => {
        const harness = createHarness();
        resources.recovery.add(7);
        resources.copies.set('current-A', { ownerWebContentsId: 7 });
        resources.discard.mockRejectedValueOnce(new Error('disk failure'));
        harness.emitWindowEvent('close', { preventDefault: vi.fn() });
        harness.emitResponse({
            requestId: 'close-request-1',
            decision: 'discard',
        });
        await vi.waitFor(() =>
            expect(harness.logger.warn).toHaveBeenCalledWith('[window-close] Could not retire window resources', {
                windowId: harness.window.id,
                errorMessage: 'Error: disk failure',
            }),
        );
        expect([...resources.copies.keys()]).toEqual(['current-A']);
        expect(resources.recovery.has(7)).toBe(true);
    });

    it.each(['save', 'discard'] as const)('allows an explicit %s decision to close the window', (decision) => {
        const harness = createHarness();
        const closeEvent = { preventDefault: vi.fn() };

        harness.emitWindowEvent('close', closeEvent);
        expect(closeEvent.preventDefault).toHaveBeenCalledOnce();
        expect(harness.webContents.send).toHaveBeenCalledWith(CORE_IPC_EVENT_CHANNELS.windowCloseRequest, { requestId: 'close-request-1' });

        harness.emitResponse({
            requestId: 'close-request-1',
            decision,
        });

        expect(harness.window.close).toHaveBeenCalledOnce();
        expect(harness.ipcMain.removeListener).toHaveBeenCalledWith(CORE_IPC_SEND_CHANNELS.windowCloseResponse, expect.any(Function));
    });

    it('does not leave a one-shot approval armed when another listener vetoes close', () => {
        const harness = createHarness();
        resources.recovery.add(7);
        resources.copies.set('vetoed', { ownerWebContentsId: 7 });
        harness.window.on('close', (...args: unknown[]) => {
            const event = args[0] as { preventDefault(): void };
            event.preventDefault();
        });

        harness.emitWindowEvent('close', { preventDefault: vi.fn() });
        harness.emitResponse({
            requestId: 'close-request-1',
            decision: 'save',
        });
        harness.webContents.send.mockClear();

        harness.emitWindowEvent('close', { preventDefault: vi.fn() });

        expect(harness.webContents.send).toHaveBeenCalledWith(CORE_IPC_EVENT_CHANNELS.windowCloseRequest, { requestId: 'close-request-2' });
        expect(resources.recovery.has(7)).toBe(true);
        expect(resources.copies.has('vetoed')).toBe(true);
        harness.cleanup();
    });

    it('never closes on an acknowledgment and ignores one from the wrong sender or request', async () => {
        vi.useFakeTimers();
        const harness = createHarness({ timeoutMs: 25 });

        harness.emitWindowEvent('close', { preventDefault: vi.fn() });
        harness.emitResponse(
            {
                requestId: 'close-request-1',
                status: 'acknowledged',
            },
            {},
        );
        harness.emitResponse({
            requestId: 'close-request-other',
            status: 'acknowledged',
        });
        await vi.advanceTimersByTimeAsync(25);

        expect(harness.window.close).not.toHaveBeenCalled();
        expect(harness.logger.warn).toHaveBeenCalledWith('[window-close] Renderer close handshake timed out; keeping the window open', {
            windowId: harness.window.id,
            timeoutMs: 25,
        });
        harness.emitResponse({
            requestId: 'close-request-1',
            decision: 'save',
        });
        expect(harness.window.close).not.toHaveBeenCalled();
    });

    it.each([
        {
            name: 'renderer process loss',
            emit: (harness: ReturnType<typeof createHarness>) =>
                harness.emitWebContentsEvent('render-process-gone', {}, { reason: 'crashed' }),
        },
        {
            name: 'main-frame replacement',
            emit: (harness: ReturnType<typeof createHarness>) =>
                harness.emitWebContentsEvent('did-start-navigation', {}, 'app://reload', false, true),
        },
    ])('settles an acknowledged request on $name without closing', ({ emit }) => {
        const harness = createHarness();
        resources.recovery.add(7);
        resources.copies.set('interrupted', { ownerWebContentsId: 7 });

        harness.emitWindowEvent('close', { preventDefault: vi.fn() });
        harness.emitResponse({
            requestId: 'close-request-1',
            status: 'acknowledged',
        });
        emit(harness);
        harness.emitResponse({
            requestId: 'close-request-1',
            decision: 'save',
        });
        expect(harness.window.close).not.toHaveBeenCalled();
        expect(resources.recovery.has(7)).toBe(true);
        expect(resources.copies.has('interrupted')).toBe(true);

        harness.emitWindowEvent('close', { preventDefault: vi.fn() });
        expect(harness.webContents.send).toHaveBeenLastCalledWith(CORE_IPC_EVENT_CHANNELS.windowCloseRequest, {
            requestId: 'close-request-2',
        });
    });

    it('removes its renderer listeners when the destroyed window refuses property reads', () => {
        const harness = createHarness();
        // Electron throws "Object has been destroyed" for getters by 'closed'.
        Object.defineProperty(harness.window, 'webContents', {
            get() {
                throw new TypeError('Object has been destroyed');
            },
        });

        expect(() => harness.emitWindowEvent('closed')).not.toThrow();
        expect(harness.webContentsHandlers.get('render-process-gone')?.size ?? 0).toBe(0);
        expect(harness.webContentsHandlers.get('did-start-navigation')?.size ?? 0).toBe(0);
    });

    it('keeps the window open and logs an unavailable renderer decision', () => {
        const harness = createHarness();

        harness.emitWindowEvent('close', { preventDefault: vi.fn() });
        harness.emitResponse({
            requestId: 'close-request-1',
            status: 'unavailable',
            reason: 'multiple-handlers',
        });

        expect(harness.window.close).not.toHaveBeenCalled();
        expect(harness.logger.warn).toHaveBeenCalledWith(
            '[window-close] Renderer could not provide a close decision; keeping the window open',
            {
                windowId: harness.window.id,
                reason: 'multiple-handlers',
            },
        );
    });

    it('fails closed when sending the request fails', () => {
        const harness = createHarness();
        harness.webContents.send.mockImplementationOnce(() => {
            throw new Error('renderer unavailable');
        });

        const closeEvent = { preventDefault: vi.fn() };
        harness.emitWindowEvent('close', closeEvent);

        expect(closeEvent.preventDefault).toHaveBeenCalledOnce();
        expect(harness.window.close).not.toHaveBeenCalled();
        expect(harness.logger.warn).toHaveBeenCalledWith('[window-close] Failed to send close request; keeping the window open', {
            windowId: harness.window.id,
            errorMessage: 'Error: renderer unavailable',
        });
    });

    it('lets coordinated shutdown bypass the user close handshake', () => {
        const harness = createHarness({ shouldBypass: () => true });
        const closeEvent = { preventDefault: vi.fn() };

        harness.emitWindowEvent('close', closeEvent);

        expect(closeEvent.preventDefault).not.toHaveBeenCalled();
        expect(harness.webContents.send).not.toHaveBeenCalled();
    });

    it('pins production close-handshake and startup-readiness defaults and scopes overrides to automation sessions', () => {
        expect(NATIVE_WINDOW_CLOSE_HANDSHAKE_TIMEOUT_MS).toBe(10_000);
        expect(resolveNativeWindowCloseHandshakeTimeoutMs(undefined, {}, false)).toBe(10_000);
        expect(
            resolveNativeWindowCloseHandshakeTimeoutMs(undefined, { [AUTOMATION_WINDOW_CLOSE_HANDSHAKE_TIMEOUT_ENV]: '1500' }, false),
        ).toBe(10_000);
        expect(
            resolveNativeWindowCloseHandshakeTimeoutMs(undefined, { [AUTOMATION_WINDOW_CLOSE_HANDSHAKE_TIMEOUT_ENV]: '1500' }, true),
        ).toBe(1_500);
        expect(resolveNativeWindowCloseHandshakeTimeoutMs(undefined, { [AUTOMATION_WINDOW_CLOSE_HANDSHAKE_TIMEOUT_ENV]: '50' }, true)).toBe(
            10_000,
        );
        expect(
            resolveNativeWindowCloseHandshakeTimeoutMs(undefined, { [AUTOMATION_WINDOW_CLOSE_HANDSHAKE_TIMEOUT_ENV]: '99999' }, true),
        ).toBe(10_000);
        expect(resolveNativeWindowCloseHandshakeTimeoutMs(250, { [AUTOMATION_WINDOW_CLOSE_HANDSHAKE_TIMEOUT_ENV]: '1500' }, true)).toBe(
            250,
        );

        expect(STARTUP_OPEN_VISUAL_READY_TIMEOUT_MS).toBe(15_000);
        expect(resolveStartupOpenVisualReadyTimeoutMs({ [AUTOMATION_STARTUP_OPEN_VISUAL_READY_TIMEOUT_KEY]: 1_000 }, false)).toBe(15_000);
        expect(resolveStartupOpenVisualReadyTimeoutMs({ [AUTOMATION_STARTUP_OPEN_VISUAL_READY_TIMEOUT_KEY]: 1_000 }, true)).toBe(1_000);
        expect(resolveStartupOpenVisualReadyTimeoutMs({ [AUTOMATION_STARTUP_OPEN_VISUAL_READY_TIMEOUT_KEY]: 50 }, true)).toBe(15_000);
        expect(resolveStartupOpenVisualReadyTimeoutMs({ [AUTOMATION_STARTUP_OPEN_VISUAL_READY_TIMEOUT_KEY]: 99_999 }, true)).toBe(15_000);
    });
});
