import { EventEmitter } from 'node:events';
import type * as TCreateLoggerModule from '@electron/utils/createLogger';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { TRegisteredHandler } from '@tests/unit/electron/helpers/ipcRegistryHarness';

type TMockSettings = Record<string, unknown>;
type TMockSettingsUpdater = (settings: TMockSettings) => Partial<TMockSettings> | undefined | Promise<Partial<TMockSettings> | undefined>;

const mocks = vi.hoisted(() => {
    const agentService = { shutdownAssistant: vi.fn(async () => undefined) };
    return {
        handlers: new Map<string, TRegisteredHandler>(),
        logger: {
            debug: vi.fn(),
            info: vi.fn(),
            warn: vi.fn(),
            error: vi.fn(),
        },
        writeLogRecord: vi.fn(),
        registeredWindowsById: new Map<number, unknown>(),
        browserWindowFromWebContents: vi.fn(),
        getWindowByIdFromRegistry: vi.fn(),
        createAgentService: vi.fn(() => agentService),
    };
});

vi.mock('electron', () => ({
    BrowserWindow: { fromWebContents: mocks.browserWindowFromWebContents },
    ipcMain: {
        on: (channel: string, handler: TRegisteredHandler) => {
            mocks.handlers.set(channel, handler);
        },
        handle: vi.fn(),
    },
    shell: { openExternal: vi.fn() },
    webContents: { fromId: vi.fn(() => null) },
}));

vi.mock('@contracts/externalUrl', () => ({ sanitizeAllowedExternalUrl: (value: unknown) => value }));
vi.mock('@electron/features/agent/public', () => ({ createAgentService: mocks.createAgentService }));
vi.mock('@electron/features/documents/documentsMainBindings', () => ({
    DOCUMENTS_DIRECT_ARG_DECODERS: {},
    documentsMainBindings: {},
    registerDocumentsDirectIpc: vi.fn(),
}));
vi.mock('@electron/features/image-export/public', () => ({ imageExportMainBindings: new Proxy({}, { get: () => vi.fn() }) }));
vi.mock('@electron/features/ocr/mainBindings', () => ({ ocrMainBindings: new Proxy({}, { get: () => vi.fn() }) }));
vi.mock('@electron/features/page-ops/public', () => ({ pageOpsMainBindings: new Proxy({}, { get: () => vi.fn() }) }));
vi.mock('@electron/features/search/public', () => ({ prepareSearchMainBindings: () => new Proxy({}, { get: () => vi.fn() }) }));
vi.mock('@electron/menu', () => ({ updateRecentFilesMenu: vi.fn() }));
vi.mock('@electron/settings', () => ({
    loadSettings: vi.fn(async () => ({})),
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
}));
vi.mock('@electron/windowTabTransfer', () => ({
    acknowledgeWindowTabTransfer: vi.fn(),
    requestWindowTabTransfer: vi.fn(),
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
    setElectronLocale: vi.fn(async () => {}),
    te: (key: string) => key,
}));
vi.mock('@electron/utils/createLogger', async (importOriginal) => ({
    redactLogData: (await importOriginal<typeof TCreateLoggerModule>()).redactLogData,
    createLogger: () => mocks.logger,
    writeLogRecord: mocks.writeLogRecord,
}));
vi.mock('@electron/config', () => ({ config: { renderer: { trustedUrl: 'https://trusted.example/electron' } } }));

function createSender(id: number) {
    const sender = Object.assign(new EventEmitter(), {
        id,
        isDestroyed: () => false,
        getURL: () => 'https://trusted.example/electron',
        mainFrame: null,
    });
    mocks.registeredWindowsById.set(id, {
        id,
        webContents: sender,
        isDestroyed: () => false,
    });
    return sender;
}

describe('renderer log registry', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.handlers.clear();
        mocks.registeredWindowsById.clear();
        mocks.browserWindowFromWebContents.mockImplementation((sender: { id?: number }) =>
            typeof sender.id === 'number' ? (mocks.registeredWindowsById.get(sender.id) ?? null) : null,
        );
        mocks.getWindowByIdFromRegistry.mockImplementation((windowId: number) => mocks.registeredWindowsById.get(windowId) ?? null);
    });

    it('keeps nested renderer payloads structured instead of collapsing them to [Object]', async () => {
        const { registerIpcHandlers } = await import('@electron/platform-ipc/registerIpcHandlers');
        registerIpcHandlers();

        const handler = mocks.handlers.get('renderer:log');
        expect(handler).toBeTypeOf('function');

        const sender = createSender(8);
        handler?.(
            {
                sender,
                senderFrame: null,
            },
            {
                level: 'info',
                section: 'search',
                message: 'payload',
                timestamp: '2026-03-21T00:00:00.000Z',
                data: {
                    nested: { value: 1 },
                    items: ['child'],
                },
            },
        );

        expect(mocks.writeLogRecord).toHaveBeenLastCalledWith(
            expect.objectContaining({
                level: 'info',
                proc: 'renderer',
                scope: 'search',
                msg: 'payload',
                window: 8,
                data: {
                    nested: { value: 1 },
                    items: ['child'],
                },
            }),
            { stdout: false },
        );
    });

    it('reuses a renderer-owned failure receipt without creating a main occurrence', async () => {
        const { registerIpcHandlers } = await import('@electron/platform-ipc/registerIpcHandlers');
        registerIpcHandlers();

        const handler = mocks.handlers.get('renderer:log');
        const sender = createSender(10);
        const failureRef = {
            eventId: '0123456789abcdef0123456789abcdef',
            code: 'RENDERER_ERROR_GUARD_FAILED',
            occurredAt: 1,
            severity: 'error',
        };
        handler?.(
            {
                sender,
                senderFrame: null,
            },
            {
                level: 'error',
                section: 'renderer-guard',
                message: 'Renderer failure',
                timestamp: '2026-03-21T00:00:00.000Z',
                failureRef,
            },
        );

        expect(mocks.logger.error).not.toHaveBeenCalled();
        expect(mocks.writeLogRecord).toHaveBeenLastCalledWith(
            expect.objectContaining({
                level: 'error',
                proc: 'renderer',
                msg: 'Renderer failure',
                errorId: failureRef.eventId,
                code: failureRef.code,
            }),
            { stdout: false },
        );
    });
});

describe('normalizeRendererLogEntry', () => {
    it('falls back to info level when level is an unknown string', async () => {
        const { normalizeRendererLogEntry } = await import('@electron/platform-ipc/registerIpcHandlers');
        const entry = normalizeRendererLogEntry({
            level: 'critical',
            section: 'search',
            message: 'hello',
            timestamp: '2026-03-21T00:00:00.000Z',
        });
        expect(entry.level).toBe('info');
    });

    it('keeps only a valid closed failure receipt', async () => {
        const { normalizeRendererLogEntry } = await import('@electron/platform-ipc/registerIpcHandlers');
        const failureRef = {
            eventId: '0123456789abcdef0123456789abcdef',
            code: 'RENDERER_ERROR_GUARD_FAILED',
            occurredAt: 1,
            severity: 'error',
        };

        expect(
            normalizeRendererLogEntry({
                level: 'error',
                failureRef,
            }).failureRef,
        ).toEqual(failureRef);
        expect(
            normalizeRendererLogEntry({
                level: 'error',
                failureRef: {
                    ...failureRef,
                    rawMessage: 'private',
                },
            }),
        ).not.toHaveProperty('failureRef');
    });

    it('drops extra metadata fields not in the canonical entry shape', async () => {
        const { normalizeRendererLogEntry } = await import('@electron/platform-ipc/registerIpcHandlers');
        const entry = normalizeRendererLogEntry({
            level: 'info',
            section: 'search',
            message: 'm',
            timestamp: '2026-03-21T00:00:00.000Z',
            extra: 'should-be-dropped',
            anotherField: { nested: true },
        });
        expect(entry).toEqual({
            level: 'info',
            section: 'search',
            message: 'm',
            timestamp: '2026-03-21T00:00:00.000Z',
        });
        expect(Object.keys(entry).sort()).toEqual(['level', 'message', 'section', 'timestamp']);
    });

    it('uses defaults for null payload', async () => {
        const { normalizeRendererLogEntry } = await import('@electron/platform-ipc/registerIpcHandlers');
        const entry = normalizeRendererLogEntry(null);
        expect(entry.level).toBe('info');
        expect(entry.section).toBe('unknown');
        expect(entry.message).toBe('<empty>');
        expect(entry.data).toBeUndefined();
        expect(entry.timestamp).toMatch(/\d{4}-\d{2}-\d{2}T/);
    });

    it('retains bounded redacted details of nested errors serialized by the renderer', async () => {
        const { normalizeRendererLogEntry } = await import('@electron/platform-ipc/registerIpcHandlers');
        const entry = normalizeRendererLogEntry({
            level: 'error',
            message: 'Failed to invalidate',
            data: {
                category: 'operation',
                error: {
                    name: 'RangeError',
                    message: 'Invalid page in /Users/example/private/document.pdf',
                    stack: 'RangeError: Invalid page\n at navigation.ts:115:32',
                    unrelated: { large: true },
                },
            },
        });
        const data = entry.data as { error: unknown };
        expect(data.error).toMatchObject({
            name: 'RangeError',
            message: expect.stringContaining('Invalid page'),
            stack: expect.stringContaining('navigation.ts:115:32'),
        });
        expect(JSON.stringify(entry.data)).not.toContain('/Users/example/private/document.pdf');
    });

    it('redacts secrets and local paths before serializing renderer log fields', async () => {
        const { normalizeRendererLogEntry } = await import('@electron/platform-ipc/registerIpcHandlers');
        const entry = normalizeRendererLogEntry({
            level: 'info',
            section: 'search',
            message: 'authorization: secret-token opened /Users/example/private/report.pdf',
            data: {
                fileUrl: 'file:///Users/example/private/report.pdf',
                bearer: 'Bearer abc.def.ghi',
                nested: { path: '/Users/example/private/nested.pdf' },
            },
        });

        expect(entry.message).toContain('[redacted-secret]');
        expect(entry.message).toContain('/Users/[redacted]');
        expect(entry.message).not.toContain('secret-token');
        expect(entry.message).not.toContain('/Users/example/private');
        expect(JSON.stringify(entry.data)).toContain('file://[redacted]');
        expect(JSON.stringify(entry.data)).toContain('Bearer [redacted]');
        expect(JSON.stringify(entry.data)).not.toContain('abc.def.ghi');
        expect(JSON.stringify(entry.data)).not.toContain('/Users/example/private/report.pdf');
    });

    it('redacts URL secrets while preserving renderer log routing details', async () => {
        const { normalizeRendererLogEntry } = await import('@electron/platform-ipc/registerIpcHandlers');
        const entry = normalizeRendererLogEntry({
            level: 'error',
            section: 'updates',
            message:
                'GET https://user:pass@updates.example.test:8443/releases/latest?channel=stable&channel=beta&token=secret#private failed',
        });

        expect(entry.message).toBe(
            'GET https://[redacted]@updates.example.test:8443/releases/latest?channel=[redacted]&channel=[redacted]&token=[redacted]#[redacted] failed',
        );
    });

    it('redacts secret-named properties in structured renderer data', async () => {
        const { normalizeRendererLogEntry } = await import('@electron/platform-ipc/registerIpcHandlers');
        const entry = normalizeRendererLogEntry({
            message: 'failed',
            data: {
                authorization: 'super-secret',
                apiKey: 'api-secret',
            },
        });

        expect(JSON.stringify(entry.data)).not.toContain('super-secret');
        expect(JSON.stringify(entry.data)).not.toContain('api-secret');
        expect(JSON.stringify(entry.data)).toContain('"authorization":"[redacted-secret]"');
        expect(JSON.stringify(entry.data)).toContain('"apiKey":"[redacted-secret]"');
    });
});
