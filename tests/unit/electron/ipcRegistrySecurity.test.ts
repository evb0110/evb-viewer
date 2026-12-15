import { EventEmitter } from 'node:events';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { IRegisteredEvent, TRegisteredHandler } from '@tests/unit/electron/helpers/ipcRegistryHarness';
import { ASSISTANT_MAX_IMAGE_ATTACHMENTS, ASSISTANT_MAX_IMAGE_BYTES } from '@contracts/agent';
import { createRawIpcRegistrationAudit } from '@electron/platform-ipc/rawIpcRegistration';

const ipcRegistrySecurityImportTimeoutMs = 10_000;
interface IRegisterRendererLogBridgeMock {
    registerListener?: (channel: string, handler: (...args: unknown[]) => void) => void;
}

const mocks = vi.hoisted(() => {
    const agentState = {
        supported: true,
        enabled: false,
        instances: [],
        selection: null,
        chat: null,
    };
    const agentService = {
        getMcpIntegrationStatus: vi.fn(async () => ({
            enabled: false,
            running: false,
            codexRegistrationState: 'unknown',
            serverUrl: null,
            error: null,
        })),
        setMcpIntegrationEnabled: vi.fn(async () => ({
            ok: true,
            status: {
                enabled: false,
                running: false,
                codexRegistrationState: 'unknown',
                serverUrl: null,
                error: null,
            },
        })),
        getAssistantInstances: vi.fn(async () => ({
            ok: true,
            instances: [],
        })),
        saveAssistantInstances: vi.fn(async () => ({
            ok: true,
            instances: [],
        })),
        getAssistantState: vi.fn(async () => agentState),
        sendAssistantMessage: vi.fn(async () => ({
            ok: true,
            state: agentState,
        })),
        interruptAssistant: vi.fn(async () => agentState),
        resetAssistantChat: vi.fn(async () => agentState),
        disposeAssistantTab: vi.fn(async () => ({ ok: true })),
        submitWorkspaceSnapshot: vi.fn(async () => ({ accepted: true })),
        submitCommandResponse: vi.fn(async () => ({ accepted: true })),
        shutdownAssistant: vi.fn(async () => undefined),
    };
    const scanCleanupDispose = vi.fn(async () => undefined);
    const scanCleanupMainBindings = new Proxy(
        { pruneGeneratedOutputs: vi.fn(async () => 0) },
        {
            get(target, property, receiver) {
                if (property === 'then') {
                    return undefined;
                }
                if (property === 'disposeScanCleanupMainBindings') {
                    return scanCleanupDispose;
                }
                if (Reflect.has(target, property)) {
                    return Reflect.get(target, property, receiver);
                }
                return vi.fn(async () => undefined);
            },
        },
    );

    return {
        events: new Map<string, (event: IRegisteredEvent, ...args: unknown[]) => void>(),
        handlers: new Map<string, TRegisteredHandler>(),
        attachSerializedPdfPersistencePort: vi.fn(),
        logger: {
            debug: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
            error: vi.fn(),
        },
        registeredWindowsById: new Map<number, unknown>(),
        browserWindowFromWebContents: vi.fn(),
        getWindowByIdFromRegistry: vi.fn(),
        loadSettings: vi.fn(async () => ({
            theme: 'dark',
            locale: 'en',
        })),
        updateSettings: vi.fn(),
        setElectronLocale: vi.fn(async () => {}),
        updateRecentFilesMenu: vi.fn(),
        agentService,
        scanCleanupDispose,
        scanCleanupMainBindings,
        createAgentService: vi.fn(() => agentService),
        registerDocumentRevisionEventBridge: vi.fn(),
        registerDocumentRevisionInvalidationEffects: vi.fn(),
        allowOpenPath: vi.fn(),
        isSupportedOpenPath: vi.fn((_path: unknown) => true),
        requireOpenPath: vi.fn((..._args: unknown[]) => undefined),
        requireManagedWorkingCopyPath: vi.fn((..._args: unknown[]) => undefined),
        sanitizeAllowedExternalUrl: vi.fn((value: unknown) => value),
        shellOpenExternal: vi.fn(),
        acknowledgeWindowTabTransfer: vi.fn(),
        requestWindowTabTransfer: vi.fn(),
    };
});

vi.mock('electron', () => ({
    BrowserWindow: { fromWebContents: mocks.browserWindowFromWebContents },
    ipcMain: {
        on: (channel: string, handler: (event: IRegisteredEvent, ...args: unknown[]) => void) => {
            mocks.events.set(channel, handler);
        },
        handle: (channel: string, handler: TRegisteredHandler) => {
            mocks.handlers.set(channel, handler);
        },
    },
    shell: { openExternal: mocks.shellOpenExternal },
    webContents: { fromId: vi.fn(() => null) },
}));

vi.mock('@contracts/externalUrl', () => ({ sanitizeAllowedExternalUrl: mocks.sanitizeAllowedExternalUrl }));
vi.mock('@electron/config', () => ({ config: { renderer: { trustedUrl: 'http://127.0.0.1:41001/electron' } } }));
vi.mock('@electron/features/agent/public', () => ({ createAgentService: mocks.createAgentService }));
vi.mock('@electron/features/documents/public', () => ({
    attachSerializedPdfPersistencePort: mocks.attachSerializedPdfPersistencePort,
    registerDocumentRevisionEventBridge: mocks.registerDocumentRevisionEventBridge,
    registerDocumentRevisionInvalidationEffects: mocks.registerDocumentRevisionInvalidationEffects,
}));
vi.mock('@electron/file-access/openPathCapabilities', () => ({
    allowOpenPath: (...args: unknown[]) => mocks.allowOpenPath(...args),
    requireOpenPath: (...args: unknown[]) => mocks.requireOpenPath(...args),
}));
vi.mock('@electron/image/pdfConversion', () => ({ isSupportedOpenPath: (path: unknown) => mocks.isSupportedOpenPath(path) }));
vi.mock('@electron/file-access/documentStore', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    requireManagedWorkingCopyPath: (path: unknown, owner: unknown) => mocks.requireManagedWorkingCopyPath(path, owner),
}));
vi.mock('@electron/features/image-export/public', () => ({ imageExportMainBindings: new Proxy({}, { get: () => vi.fn() }) }));
vi.mock('@electron/features/ocr/mainBindings', () => ({ ocrMainBindings: new Proxy({}, { get: () => vi.fn() }) }));
vi.mock('@electron/features/page-ops/public', () => ({ pageOpsMainBindings: new Proxy({}, { get: () => vi.fn() }) }));
vi.mock('@electron/features/scan-cleanup/scanCleanupMainBindings', () => ({ scanCleanupMainBindings: mocks.scanCleanupMainBindings }));
vi.mock('@electron/features/search/public', () => ({ prepareSearchMainBindings: () => new Proxy({}, { get: () => vi.fn() }) }));
vi.mock('@electron/menu', () => ({ updateRecentFilesMenu: mocks.updateRecentFilesMenu }));
vi.mock('@electron/settings', () => ({
    loadSettings: mocks.loadSettings,
    updateSettings: mocks.updateSettings,
}));
vi.mock('@electron/windowTabTransfer', () => ({
    acknowledgeWindowTabTransfer: mocks.acknowledgeWindowTabTransfer,
    requestWindowTabTransfer: mocks.requestWindowTabTransfer,
}));
vi.mock('@electron/window/registry', () => ({
    getAllRegisteredAppWindows: vi.fn(() => Array.from(mocks.registeredWindowsById.values())),
    getWindowByIdFromRegistry: mocks.getWindowByIdFromRegistry,
}));
vi.mock('@electron/updates', () => ({
    deferDownloadedUpdate: vi.fn(),
    downloadAvailableUpdate: vi.fn(),
    getUpdateChannel: vi.fn(async () => ({ supported: true, channel: 'stable', buildChannel: 'stable' })),
    setUpdateChannel: vi.fn(async () => ({ supported: true, channel: 'nightly', buildChannel: 'stable' })),
    getUpdateStatus: vi.fn(() => ({ phase: 'idle' })),
    installDownloadedUpdate: vi.fn(),
    skipUpdateVersion: vi.fn(),
    triggerManualUpdateCheck: vi.fn(),
}));
vi.mock('@electron/te', () => ({
    setElectronLocale: mocks.setElectronLocale,
    te: (key: string) => key,
}));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => mocks.logger }));
vi.mock('@electron/platform-ipc/rendererLogBridge', () => ({
    normalizeRendererLogEntry: vi.fn(),
    registerRendererLogBridge: vi.fn((options: IRegisterRendererLogBridgeMock) =>
        options.registerListener?.('renderer:log', () => undefined),
    ),
}));

let nextSenderId = 7;
let rawIpcRegistrationAudit = createRawIpcRegistrationAudit();

function createEvent(url: string): IRegisteredEvent {
    const mainFrame = { url };
    const senderId = nextSenderId;
    nextSenderId += 1;
    const sender = Object.assign(new EventEmitter(), {
        id: senderId,
        isDestroyed: () => false,
        getURL: () => url,
        mainFrame,
    });
    const window = {
        id: sender.id,
        webContents: sender,
        isDestroyed: () => false,
    };
    mocks.registeredWindowsById.set(sender.id, window);
    return {
        sender,
        senderFrame: mainFrame,
    };
}

function createDestroyedEvent(url = 'http://127.0.0.1:41001/electron'): IRegisteredEvent {
    const event = createEvent(url);
    return {
        ...event,
        sender: {
            ...(event.sender as object),
            isDestroyed: () => true,
        },
    };
}

function createSubframeEvent(url = 'http://127.0.0.1:41001/electron'): IRegisteredEvent {
    const event = createEvent(url);
    return {
        ...event,
        senderFrame: { url },
    };
}

async function getSettingsHandler() {
    const { registerIpcHandlers } = await import('@electron/platform-ipc/registerIpcHandlers');
    registerIpcHandlers({ rawIpcRegistrationAudit });

    const handler = mocks.handlers.get('settings:get');
    expect(handler).toBeTypeOf('function');
    return handler!;
}

describe('IPC registry sender trust', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.handlers.clear();
        mocks.events.clear();
        mocks.registeredWindowsById.clear();
        nextSenderId = 7;
        rawIpcRegistrationAudit = createRawIpcRegistrationAudit();
        mocks.sanitizeAllowedExternalUrl.mockImplementation((value: unknown) => value);
        mocks.browserWindowFromWebContents.mockImplementation((sender: { id?: number }) =>
            typeof sender.id === 'number'
                ? (mocks.registeredWindowsById.get(sender.id) ?? {
                      id: sender.id,
                      webContents: sender,
                      isDestroyed: () => false,
                  })
                : null,
        );
        mocks.getWindowByIdFromRegistry.mockImplementation((windowId: number) => mocks.registeredWindowsById.get(windowId) ?? null);
    });

    it(
        'rejects same-origin senders outside the configured renderer route',
        async () => {
            const handler = await getSettingsHandler();

            await expect(handler(createEvent('http://127.0.0.1:41001/admin'))).rejects.toThrow('IPC sender is not trusted');

            expect(mocks.loadSettings).not.toHaveBeenCalled();
            expect(mocks.logger.warn).toHaveBeenCalledWith('[ipc] Rejected request with an untrusted sender URL', {
                channel: 'settings:get',
                senderDescription: 'http://127.0.0.1:41001/admin',
                trustedUrl: 'http://127.0.0.1:41001/electron',
            });
        },
        ipcRegistrySecurityImportTimeoutMs,
    );

    it(
        'requires a trusted top-level window and a valid update channel before changing feeds',
        async () => {
            const { registerIpcHandlers } = await import('@electron/platform-ipc/registerIpcHandlers');
            registerIpcHandlers();
            const setChannel = mocks.handlers.get('updates:setChannel');
            const getChannel = mocks.handlers.get('updates:getChannel');
            const trusted = createEvent('http://127.0.0.1:41001/electron/settings');
            await expect(getChannel?.(createSubframeEvent())).rejects.toThrow('IPC sender is not trusted');
            await expect(setChannel?.(createSubframeEvent(), 'nightly')).rejects.toThrow('IPC sender is not trusted');
            await expect(setChannel?.(trusted, 'preview')).rejects.toThrow('Invalid IPC arguments for updates:setChannel');
            await expect(getChannel?.(trusted)).resolves.toMatchObject({ channel: 'stable' });
            await expect(setChannel?.(trusted, 'nightly')).resolves.toMatchObject({ channel: 'nightly' });
            const updates = await import('@electron/updates');
            expect(updates.setUpdateChannel).toHaveBeenCalledExactlyOnceWith(
                expect.objectContaining({ sender: trusted.sender }),
                'nightly',
            );
        },
        ipcRegistrySecurityImportTimeoutMs,
    );

    it('rejects trusted-route senders whose BrowserWindow is not registered', async () => {
        const handler = await getSettingsHandler();
        const event = createEvent('http://127.0.0.1:41001/electron/settings');
        mocks.registeredWindowsById.clear();

        await expect(handler(event)).rejects.toThrow('IPC sender is not trusted');

        expect(mocks.loadSettings).not.toHaveBeenCalled();
        expect(mocks.logger.warn).toHaveBeenCalledWith('[ipc] Rejected request from an unregistered sender window', {
            channel: 'settings:get',
        });
    });

    it(
        'requires a trusted sender and a valid startup phase on rendererReady',
        async () => {
            const onRendererReady = vi.fn();
            const shellInteractive = { phase: 'shell-interactive' };
            const rendererFailure = { phase: 'failed', reason: 'renderer-error' };
            const { registerIpcHandlers } = await import('@electron/platform-ipc/registerIpcHandlers');
            registerIpcHandlers({ onRendererReady });

            const filePortHandler = mocks.events.get('file:savePdfData:port');
            const rendererReadyHandler = mocks.events.get('app:rendererReady');
            expect(filePortHandler).toBeTypeOf('function');
            expect(rendererReadyHandler).toBeTypeOf('function');

            filePortHandler?.(createEvent('http://127.0.0.1:41001/admin'), 'session-1');
            filePortHandler?.(createDestroyedEvent(), 'session-2');
            rendererReadyHandler?.(createSubframeEvent(), shellInteractive);
            const trustedReadyEvent = createEvent('http://127.0.0.1:41001/electron/viewer');
            rendererReadyHandler?.(trustedReadyEvent);
            rendererReadyHandler?.(trustedReadyEvent, { phase: 'failed', reason: 'timed-out' });

            expect(mocks.attachSerializedPdfPersistencePort).not.toHaveBeenCalled();
            expect(onRendererReady).not.toHaveBeenCalled();

            const trustedFileEvent = createEvent('http://127.0.0.1:41001/electron/viewer');
            filePortHandler?.(trustedFileEvent, 'session-3');
            rendererReadyHandler?.(trustedReadyEvent, shellInteractive);
            rendererReadyHandler?.(trustedReadyEvent, rendererFailure);
            await vi.dynamicImportSettled();

            expect(mocks.attachSerializedPdfPersistencePort).toHaveBeenCalledWith(trustedFileEvent, 'session-3');
            expect(onRendererReady).toHaveBeenCalledWith(trustedReadyEvent, shellInteractive);
            expect(onRendererReady).toHaveBeenCalledWith(trustedReadyEvent, rendererFailure);
        },
        ipcRegistrySecurityImportTimeoutMs,
    );

    it(
        'validates lazy documents-direct invoke channels and rejects untrusted senders before loading',
        async () => {
            const { registerIpcHandlers } = await import('@electron/platform-ipc/registerIpcHandlers');
            registerIpcHandlers();

            const handler = mocks.handlers.get('dialog:registerRendererFileOpenToken');
            expect(handler).toBeTypeOf('function');

            await expect(handler?.(createEvent('http://127.0.0.1:41001/admin'), 'not-trusted')).rejects.toThrow(
                'IPC sender is not trusted',
            );
            expect(mocks.registerDocumentRevisionEventBridge).not.toHaveBeenCalled();

            const trustedEvent = createEvent('http://127.0.0.1:41001/electron/viewer');
            await expect(handler?.(trustedEvent, 123)).rejects.toThrow('Invalid IPC arguments for dialog:registerRendererFileOpenToken');
            expect(mocks.registerDocumentRevisionEventBridge).toHaveBeenCalledOnce();
            await expect(handler?.(trustedEvent, '00000000-0000-4000-8000-000000000001')).resolves.toBe(true);
        },
        ipcRegistrySecurityImportTimeoutMs,
    );

    it(
        'does not consume shell open rate-limit quota for invalid external URLs',
        async () => {
            mocks.sanitizeAllowedExternalUrl
                .mockImplementationOnce(() => {
                    throw new Error('Invalid external URL');
                })
                .mockImplementation((value: unknown) => value);
            const { registerIpcHandlers } = await import('@electron/platform-ipc/registerIpcHandlers');
            registerIpcHandlers();
            const handler = mocks.handlers.get('shell:openExternal');
            expect(handler).toBeTypeOf('function');
            const event = createEvent('http://127.0.0.1:41001/electron/viewer');

            await expect(handler?.(event, 'javascript:alert(1)')).rejects.toThrow('Invalid external URL');
            await expect(handler?.(event, 'https://example.test/')).resolves.toBeUndefined();

            expect(mocks.shellOpenExternal).toHaveBeenCalledOnce();
            expect(mocks.shellOpenExternal).toHaveBeenCalledWith('https://example.test/');
        },
        ipcRegistrySecurityImportTimeoutMs,
    );

    it(
        'rejects assistant image payloads that exceed IPC attachment budgets',
        async () => {
            const { registerIpcHandlers } = await import('@electron/platform-ipc/registerIpcHandlers');
            registerIpcHandlers();
            const handler = mocks.handlers.get('agent:sendAssistantMessage');
            expect(handler).toBeTypeOf('function');
            const event = createEvent('http://127.0.0.1:41001/electron/viewer');
            const imageAttachment = {
                type: 'image',
                id: 'image-1',
                name: 'image.png',
                mimeType: 'image/png',
                sizeBytes: 4,
                dataUrl: 'data:image/png;base64,AAAA',
            };

            const request = {
                text: 'hello',
                scope: {
                    kind: 'document',
                    key: 'document:a',
                    title: 'a.pdf',
                },
                selection: {
                    instanceId: 'codex',
                    model: 'gpt-5.4',
                    effort: 'high',
                    speedMode: 'standard',
                },
            };

            await expect(
                handler?.(event, {
                    ...request,
                    attachments: Array.from({ length: ASSISTANT_MAX_IMAGE_ATTACHMENTS + 1 }, (_, index) => ({
                        ...imageAttachment,
                        id: `image-${index}`,
                    })),
                }),
            ).rejects.toThrow('Invalid IPC arguments for agent:sendAssistantMessage');

            await expect(
                handler?.(event, {
                    ...request,
                    attachments: [
                        {
                            ...imageAttachment,
                            sizeBytes: ASSISTANT_MAX_IMAGE_BYTES + 1,
                        },
                    ],
                }),
            ).rejects.toThrow('Invalid IPC arguments for agent:sendAssistantMessage');

            await expect(
                handler?.(event, {
                    ...request,
                    attachments: [
                        {
                            ...imageAttachment,
                            dataUrl: `data:image/png;base64,${'A'.repeat(Math.ceil(ASSISTANT_MAX_IMAGE_BYTES / 3) * 4 + 129)}`,
                        },
                    ],
                }),
            ).rejects.toThrow('Invalid IPC arguments for agent:sendAssistantMessage');
            expect(mocks.agentService.sendAssistantMessage).not.toHaveBeenCalled();
            await expect(
                handler?.(event, {
                    ...request,
                    attachments: [imageAttachment],
                }),
            ).resolves.toMatchObject({ ok: true });
        },
        ipcRegistrySecurityImportTimeoutMs,
    );

    it(
        'rejects malformed tab transfer payloads before calling the transfer broker',
        async () => {
            const { registerIpcHandlers } = await import('@electron/platform-ipc/registerIpcHandlers');
            registerIpcHandlers();
            const handler = mocks.handlers.get('tabs:transfer');
            expect(handler).toBeTypeOf('function');
            const event = createEvent('http://127.0.0.1:41001/electron/viewer');
            const validTab = {
                fileName: 'doc.pdf',
                originalPath: '/tmp/doc.pdf',
                isDirty: false,
                isDjvu: false,
            };

            await expect(
                handler?.(event, {
                    target: {
                        kind: 'window',
                        windowId: 42,
                    },
                    payload: { kind: 'empty' },
                }),
            ).rejects.toThrow('Invalid IPC arguments for tabs:transfer');

            await expect(
                handler?.(event, {
                    target: {
                        kind: 'window',
                        windowId: 42,
                    },
                    tab: validTab,
                    payload: { kind: 'unsupported' },
                }),
            ).rejects.toThrow('Invalid IPC arguments for tabs:transfer');

            expect(mocks.requestWindowTabTransfer).not.toHaveBeenCalled();
        },
        ipcRegistrySecurityImportTimeoutMs,
    );
});
