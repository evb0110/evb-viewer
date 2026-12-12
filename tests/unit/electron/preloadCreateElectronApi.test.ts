import type * as TViMockOriginalModule from '@electron/preload/debugLogBuffer';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireRequestId } from '@contracts/shared';
import { DOCUMENTS_CHANNELS } from '@electron/features/documents/contract';
import { CORE_IPC_EVENT_CHANNELS, CORE_IPC_SEND_CHANNELS, DIAGNOSTICS_POLICY_ARGUMENT_PREFIX } from '@electron/platform-ipc/coreContract';
import type * as TIpcClientModule from '@electron/preload/ipcClient';

const documentsClientMock = vi.hoisted(() => ({
    openDocumentDirect: vi.fn(async (path: string) => ({ path })),
    openDocumentDirectBatch: vi.fn(async (paths: string[]) => paths),
}));
// The open client is the one these tests observe: preload must hold a direct
// open until the renderer's file-open grant settles.
vi.mock('@electron/preload/ipcClient', async (importOriginal) => {
    const original = await importOriginal<typeof TIpcClientModule>();
    return {
        ...original,
        createPlatformFeaturePreloadClient: ((ipcRenderer, feature, directBindings) => {
            const client = original.createPlatformFeaturePreloadClient(ipcRenderer, feature, directBindings);
            return feature.key === 'documentOpen'
                ? {
                      ...client,
                      openDocumentDirect: documentsClientMock.openDocumentDirect,
                      openDocumentDirectBatch: documentsClientMock.openDocumentDirectBatch,
                  }
                : client;
        }) as typeof original.createPlatformFeaturePreloadClient,
    };
});
vi.mock('@electron/preload/debugLogBuffer', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    getDebugLogMessages: () => [],
}));

let expectedDecodedEventWarningSpy: ReturnType<typeof vi.spyOn> | null = null;

function silenceExpectedDecodedEventWarnings() {
    expectedDecodedEventWarningSpy?.mockRestore();
    expectedDecodedEventWarningSpy = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    return expectedDecodedEventWarningSpy;
}

type TIpcEventListener = (_event: unknown, payload: unknown) => void;

async function createApiHarness(
    options: {
        getPathForFile?: () => string;
        invoke?: (channel: string, ...args: unknown[]) => Promise<unknown>;
    } = {},
) {
    const listeners = new Map<string, TIpcEventListener>();
    const ipcRenderer = {
        invoke: vi.fn(options.invoke ?? (async () => undefined)),
        on: vi.fn((channel: string, handler: TIpcEventListener) => {
            listeners.set(channel, handler);
        }),
        removeListener: vi.fn(),
        send: vi.fn(),
    };
    const { createElectronApi } = await import('@electron/preload/createElectronApi');
    const api = createElectronApi(ipcRenderer as never, { getPathForFile: options.getPathForFile ?? (() => '') });
    return {
        api,
        ipcRenderer,
        listeners,
    };
}

describe('createElectronApi', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        vi.unstubAllGlobals();
    });

    afterEach(() => {
        expectedDecodedEventWarningSpy?.mockRestore();
        expectedDecodedEventWarningSpy = null;
    });

    it('forwards one renderer close decision and reports when no handler remains', async () => {
        const { api, ipcRenderer, listeners } = await createApiHarness();
        if (!api.system.onWindowCloseRequest) {
            throw new Error('Expected the native window close hook to be available');
        }

        const callback = vi.fn(() => 'discard' as const);
        const unsubscribe = api.system.onWindowCloseRequest(callback);
        const listener = listeners.get(CORE_IPC_EVENT_CHANNELS.windowCloseRequest);
        if (!listener) {
            throw new Error('Expected native window close listener to be registered');
        }

        listener({}, { requestId: 'close-1' });
        await vi.waitFor(() => {
            expect(ipcRenderer.send.mock.calls).toEqual([
                [
                    CORE_IPC_SEND_CHANNELS.windowCloseResponse,
                    {
                        requestId: 'close-1',
                        status: 'acknowledged',
                    },
                ],
                [
                    CORE_IPC_SEND_CHANNELS.windowCloseResponse,
                    {
                        decision: 'discard',
                        requestId: 'close-1',
                    },
                ],
            ]);
        });
        expect(callback).toHaveBeenCalledWith({ requestId: 'close-1' });

        unsubscribe();
        ipcRenderer.send.mockClear();
        listener({}, { requestId: 'close-2' });
        await vi.waitFor(() => {
            expect(ipcRenderer.send.mock.calls).toEqual([
                [
                    CORE_IPC_SEND_CHANNELS.windowCloseResponse,
                    {
                        requestId: 'close-2',
                        status: 'unavailable',
                        reason: 'no-handler',
                    },
                ],
            ]);
        });

        const first = api.system.onWindowCloseRequest(callback);
        const second = api.system.onWindowCloseRequest(vi.fn(() => 'save' as const));
        ipcRenderer.send.mockClear();
        listener({}, { requestId: 'close-3' });
        await vi.waitFor(() => {
            expect(ipcRenderer.send.mock.calls).toEqual([
                [
                    CORE_IPC_SEND_CHANNELS.windowCloseResponse,
                    {
                        requestId: 'close-3',
                        status: 'unavailable',
                        reason: 'multiple-handlers',
                    },
                ],
            ]);
        });
        first();
        second();
    });

    it('does not run the close handler when its acknowledgment cannot be sent', async () => {
        const { api, ipcRenderer, listeners } = await createApiHarness();
        if (!api.system.onWindowCloseRequest) {
            throw new Error('Expected the native window close hook to be available');
        }
        const callback = vi.fn(() => 'save' as const);
        api.system.onWindowCloseRequest(callback);
        ipcRenderer.send.mockImplementationOnce(() => {
            throw new Error('channel closed');
        });

        listeners.get(CORE_IPC_EVENT_CHANNELS.windowCloseRequest)?.({}, { requestId: 'close-ack-fail' });
        await Promise.resolve();
        await Promise.resolve();

        expect(callback).not.toHaveBeenCalled();
        expect(ipcRenderer.send).toHaveBeenCalledOnce();
    });

    it('reports a renderer close handler failure without converting it to cancel', async () => {
        const { api, ipcRenderer, listeners } = await createApiHarness();
        if (!api.system.onWindowCloseRequest) {
            throw new Error('Expected the native window close hook to be available');
        }
        api.system.onWindowCloseRequest(() => {
            throw new Error('dialog unavailable');
        });

        const listener = listeners.get(CORE_IPC_EVENT_CHANNELS.windowCloseRequest);
        if (!listener) {
            throw new Error('Expected native window close listener to be registered');
        }
        listener({}, { requestId: 'close-error' });

        await vi.waitFor(() => {
            expect(ipcRenderer.send).toHaveBeenCalledWith(CORE_IPC_SEND_CHANNELS.windowCloseResponse, {
                requestId: 'close-error',
                status: 'unavailable',
                reason: 'handler-error',
            });
        });
    });

    it('includes reclaimable macOS memory in the available host headroom', async () => {
        const { decodeSystemMemoryInfo } = await import('@electron/preload/createElectronApi');

        expect(
            decodeSystemMemoryInfo({
                total: 37_748_736,
                free: 143_312,
                fileBacked: 12_784_048,
                purgeable: 358_608,
            }),
        ).toEqual({
            availableBytes: 13_604_831_232,
            totalBytes: 38_654_705_664,
            freeBytes: 146_751_488,
        });
    });

    it('uses the kernel MemAvailable as Linux headroom instead of MemFree plus page cache', async () => {
        const { decodeSystemMemoryInfo } = await import('@electron/preload/createElectronApi');

        expect(
            decodeSystemMemoryInfo({
                total: 29_360_128,
                free: 3_145_728,
                available: 15_728_640,
            }),
        ).toEqual({
            availableBytes: 16_106_127_360,
            totalBytes: 30_064_771_072,
            freeBytes: 3_221_225_472,
        });
    });

    it('decodes diagnostics startup policy arguments fail-closed', async () => {
        const { readDiagnosticsPolicyArgument } = await import('@electron/preload/startupArguments');
        const validArgument = `${DIAGNOSTICS_POLICY_ARGUMENT_PREFIX}${Buffer.from(JSON.stringify({ mode: 'granted' }), 'utf8').toString(
            'base64url',
        )}`;

        expect(readDiagnosticsPolicyArgument(['electron'])).toEqual({ mode: 'unknown' });
        expect(readDiagnosticsPolicyArgument([validArgument, validArgument])).toEqual({ mode: 'unknown' });
        expect(readDiagnosticsPolicyArgument([`${DIAGNOSTICS_POLICY_ARGUMENT_PREFIX}%%%`])).toEqual({ mode: 'unknown' });
        expect(readDiagnosticsPolicyArgument([validArgument])).toEqual({ mode: 'granted' });
        expect(Object.isFrozen(readDiagnosticsPolicyArgument([validArgument]))).toBe(true);
    });

    it('decodes settings debug-log events before invoking callbacks', async () => {
        const warningSpy = silenceExpectedDecodedEventWarnings();
        const { api, ipcRenderer, listeners } = await createApiHarness();
        const callback = vi.fn();
        api.settings.onDebugLog(callback);
        const listener = listeners.get(CORE_IPC_EVENT_CHANNELS.debugLog);
        if (!listener) {
            throw new Error('Expected debug-log listener to be registered');
        }

        listener(
            {},
            {
                source: 'main',
                message: 'hello',
                timestamp: '2026-03-21T00:00:00.000Z',
                level: 'INFO',
            },
        );
        listener(
            {},
            {
                source: 'main',
                message: 'bad level',
                timestamp: '2026-03-21T00:00:00.000Z',
                level: 'TRACE',
            },
        );

        expect(callback).toHaveBeenCalledTimes(1);
        expect(callback).toHaveBeenCalledWith({
            source: 'main',
            message: 'hello',
            timestamp: '2026-03-21T00:00:00.000Z',
            level: 'INFO',
        });
        expect(warningSpy).toHaveBeenCalledWith(
            `Dropped invalid decoded IPC event payload for ${CORE_IPC_EVENT_CHANNELS.debugLog}`,
            expect.objectContaining({ level: 'TRACE' }),
        );
        expect(ipcRenderer.send).toHaveBeenCalledWith(
            CORE_IPC_SEND_CHANNELS.rendererLog,
            expect.objectContaining({
                data: expect.objectContaining({
                    channel: CORE_IPC_EVENT_CHANNELS.debugLog,
                    decoderError: expect.any(String),
                }),
            }),
        );

        listener(
            {},
            {
                source: 'main',
                message: 'bad level again',
                timestamp: '2026-03-21T00:00:00.000Z',
                level: 'TRACE',
            },
        );
        expect(ipcRenderer.send).toHaveBeenCalledTimes(1);
    });

    it('awaits renderer file-open authorization before single-file direct open', async () => {
        vi.stubGlobal('crypto', { randomUUID: () => '00000000-0000-4000-8000-000000000001' });
        const invocations: string[] = [];
        const allowDeferred: { resolve?: (allowed: boolean) => void } = {};
        const ipcRenderer = {
            invoke: vi.fn((channel: string) => {
                invocations.push(channel);
                if (channel === DOCUMENTS_CHANNELS.registerRendererFileOpenToken) {
                    return Promise.resolve(true);
                }
                if (channel === DOCUMENTS_CHANNELS.allowRendererFileOpen) {
                    return new Promise<boolean>((resolve) => {
                        allowDeferred.resolve = resolve;
                    });
                }
                return Promise.resolve();
            }),
            on: vi.fn(),
            send: vi.fn(),
        };
        const { createElectronApi } = await import('@electron/preload/createElectronApi');
        const api = createElectronApi(ipcRenderer as never, { getPathForFile: () => '/tmp/from-picker.pdf' });

        expect(api.documentPicker.getPathForFile({} as File)).toBe('/tmp/from-picker.pdf');
        const openPromise = api.documentOpen.openDocumentDirect(requireDocumentRef('/tmp/from-picker.pdf'));
        for (let i = 0; i < 5 && !allowDeferred.resolve; i += 1) {
            await Promise.resolve();
        }
        expect(documentsClientMock.openDocumentDirect).not.toHaveBeenCalled();

        if (!allowDeferred.resolve) {
            throw new Error('Expected renderer file-open authorization to be pending');
        }
        allowDeferred.resolve(true);
        await expect(openPromise).resolves.toEqual({ path: '/tmp/from-picker.pdf' });
        expect(invocations).toContain(DOCUMENTS_CHANNELS.allowRendererFileOpen);
        expect(documentsClientMock.openDocumentDirect).toHaveBeenCalledWith('/tmp/from-picker.pdf');
    });

    it('does not direct-open a picked file when renderer file-open authorization is denied', async () => {
        vi.stubGlobal('crypto', { randomUUID: () => '00000000-0000-4000-8000-000000000002' });
        const ipcRenderer = {
            invoke: vi.fn((channel: string) => {
                if (channel === DOCUMENTS_CHANNELS.registerRendererFileOpenToken) {
                    return Promise.resolve(true);
                }
                if (channel === DOCUMENTS_CHANNELS.allowRendererFileOpen) {
                    return Promise.resolve(false);
                }
                return Promise.resolve();
            }),
            on: vi.fn(),
            send: vi.fn(),
        };
        const { createElectronApi } = await import('@electron/preload/createElectronApi');
        const api = createElectronApi(ipcRenderer as never, { getPathForFile: () => '/tmp/denied-from-picker.pdf' });

        expect(api.documentPicker.getPathForFile({} as File)).toBe('/tmp/denied-from-picker.pdf');

        await expect(api.documentOpen.openDocumentDirect(requireDocumentRef('/tmp/denied-from-picker.pdf'))).resolves.toBeNull();
        expect(documentsClientMock.openDocumentDirect).not.toHaveBeenCalled();
    });

    it('chunks large renderer file-open authorization without widening the IPC grant bound', async () => {
        const filePaths = Array.from({ length: 129 }, (_, index) => `/tmp/large-batch-${index}.pdf`);
        const paths = filePaths.map((path) => requireDocumentRef(path));
        const randomUUID = vi.fn(
            (() => {
                let index = 0;
                return () => `00000000-0000-4000-8000-${String(index++).padStart(12, '0')}`;
            })(),
        );
        vi.stubGlobal('crypto', { randomUUID });
        const ipcRenderer = {
            invoke: vi.fn(async (channel: string, _payload?: unknown) => {
                if (
                    channel === DOCUMENTS_CHANNELS.registerRendererFileOpenTokens ||
                    channel === DOCUMENTS_CHANNELS.allowRendererFileOpenBatch
                ) {
                    return true;
                }
                return undefined;
            }),
            on: vi.fn(),
            send: vi.fn(),
        };
        const getPathForFile = vi.fn((file: File) => (file as File & { path: string }).path);
        const { createElectronApi } = await import('@electron/preload/createElectronApi');
        const api = createElectronApi(ipcRenderer as never, { getPathForFile });
        const files = filePaths.map((path) => ({ path }) as File & { path: string });

        expect(api.documentPicker.getPathsForFiles(files)).toEqual(paths);
        await expect(api.documentOpen.openDocumentDirectBatch(paths, requireRequestId('large-batch-open'))).resolves.toEqual(paths);

        const registerCalls = ipcRenderer.invoke.mock.calls.filter(
            ([channel]) => channel === DOCUMENTS_CHANNELS.registerRendererFileOpenTokens,
        );
        const allowCalls = ipcRenderer.invoke.mock.calls.filter(([channel]) => channel === DOCUMENTS_CHANNELS.allowRendererFileOpenBatch);
        expect(registerCalls).toHaveLength(2);
        expect(allowCalls).toHaveLength(2);
        expect(registerCalls.map((call) => (call[1] as string[]).length)).toEqual([128, 1]);
        expect(allowCalls.map((call) => (call[1] as unknown[]).length)).toEqual([128, 1]);
        expect(documentsClientMock.openDocumentDirectBatch).toHaveBeenCalledWith(paths, 'large-batch-open');
    });
});
