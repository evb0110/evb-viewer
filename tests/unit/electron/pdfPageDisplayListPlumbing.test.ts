import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IpcMainInvokeEvent } from 'electron';
import { MAX_U32 } from '@contracts/browserPageOpsWasm.generated';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { DOCUMENT_FILES_PLATFORM_FEATURE } from '@contracts/documentsPlatformFeature';
import type { TPdfPageDisplayList } from '@contracts/pdfPageDisplayList';
import { PLATFORM_FEATURE_TRANSPORTS } from '@contracts/platformFeatureTransport';
import { getDocumentFilesCapability } from '@app/utils/platformDocuments';
import { CORE_IPC_SEND_CHANNELS, IPC_INVOKE_REQUEST_ID_FIELD } from '@electron/platform-ipc/coreContract';
import { cancelIpcInvoke } from '@electron/platform-ipc/ipcInvokeCancellation';
import { registerPlatformFeatureHandlers } from '@electron/platform-ipc/validatedIpcRegistrar';
import { registerMainOperation } from '@electron/operation-lifecycle/mainOperationLifecycle';
import { createPlatformFeaturePreloadClient } from '@electron/preload/ipcClient';
import { createRequestId } from '@contracts/shared';
import {
    createHarnessEvent,
    createValidatedRegistrarHarness,
    getCapturedIpcHandler,
} from '@tests/unit/electron/helpers/validatedIpcRegistrarHarness';

const mocks = vi.hoisted(() => ({
    handlePdfPageDisplayList: vi.fn(),
    isTrustedIpcInvokeSender: vi.fn(() => true),
}));

vi.mock('electron', () => ({
    app: { isPackaged: false },
    BrowserWindow: {
        fromWebContents: vi.fn(() => null),
        getAllWindows: vi.fn(() => []),
    },
}));

vi.mock('@electron/platform-ipc/trustedIpcSender', () => ({
    isTrustedIpcInvokeSender: mocks.isTrustedIpcInvokeSender,
    isTrustedWebContentsSender: vi.fn(() => true),
}));

vi.mock('@electron/features/documents/main/nativePdfMetadata', async (importOriginal) => ({
    ...(await importOriginal<Record<string, unknown>>()),
    handlePdfPageDisplayList: mocks.handlePdfPageDisplayList,
}));

const SAMPLE_COMMANDS: TPdfPageDisplayList = [
    { op: 'save' },
    { op: 'setStrokeColor', rgb: [0, 128, 255] },
    { op: 'paint', path: { ops: [0, 1], coords: [0, 0, 50, 50] }, stroke: true },
    { op: 'restore' },
];

describe('getPdfPageDisplayList platform feature plumbing', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.isTrustedIpcInvokeSender.mockReturnValue(true);
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('registers pdf:pageDisplayList on DOCUMENT_FILES_PLATFORM_FEATURE and validates wire codecs', () => {
        const transportEntry = PLATFORM_FEATURE_TRANSPORTS.documentFiles.members.getPdfPageDisplayList;
        expect(transportEntry).toMatchObject({ channel: 'pdf:pageDisplayList' });
        expect(DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.getPdfPageDisplayList).toBe('pdf:pageDisplayList');

        const codec = DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.getPdfPageDisplayList];
        expect(
            codec.decodeArgs([
                '/managed/sample.pdf',
                {
                    expectedDocumentRevisionToken: 'drt1:rev-1',
                    pageNumber: 4,
                },
            ]),
        ).toEqual([
            '/managed/sample.pdf',
            {
                expectedDocumentRevisionToken: 'drt1:rev-1',
                pageNumber: 4,
            },
        ]);

        // Rejects invalid path, revision token, and out-of-range page numbers.
        expect(() =>
            codec.decodeArgs([
                'relative.pdf',
                {
                    expectedDocumentRevisionToken: 'drt1:rev-1',
                    pageNumber: 1,
                },
            ]),
        ).toThrow();
        expect(() =>
            codec.decodeArgs([
                '/managed/sample.pdf',
                {
                    expectedDocumentRevisionToken: '',
                    pageNumber: 1,
                },
            ]),
        ).toThrow();
        for (const badPage of [0, -1, 1.5, Number.NaN, MAX_U32 + 1]) {
            expect(() =>
                codec.decodeArgs([
                    '/managed/sample.pdf',
                    {
                        expectedDocumentRevisionToken: 'drt1:rev-1',
                        pageNumber: badPage,
                    },
                ]),
            ).toThrow();
        }

        // Accepts valid command arrays and null, rejects malformed display lists and extra keys.
        expect(codec.decodeResult({ commands: SAMPLE_COMMANDS })).toEqual({ commands: SAMPLE_COMMANDS });
        expect(codec.decodeResult({ commands: null })).toEqual({ commands: null });
        expect(() => codec.decodeResult({ commands: [{ op: 'save' }] })).toThrow();
        expect(() => codec.decodeResult({ commands: null, extra: true })).toThrow();
    });

    it('dispatches pdf:pageDisplayList through documentsMainBindings to handlePdfPageDisplayList with sender context', async () => {
        const { documentsMainBindings } = await import('@electron/features/documents/documentsMainBindings');
        const handlers = createValidatedRegistrarHarness({
            channels: DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels,
            codecs: DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs,
            register: (registrar, bindings) => {
                const registrarAdapter: Parameters<typeof registerPlatformFeatureHandlers>[0] = {
                    handle: (channel, handler) => {
                        Reflect.apply(registrar.handle, registrar, [channel, handler]);
                    },
                };
                registerPlatformFeatureHandlers(registrarAdapter, DOCUMENT_FILES_PLATFORM_FEATURE, bindings);
            },
            service: documentsMainBindings,
        });

        mocks.handlePdfPageDisplayList.mockResolvedValueOnce({ commands: SAMPLE_COMMANDS }).mockResolvedValueOnce({ commands: null });

        const handler = getCapturedIpcHandler(handlers, 'pdf:pageDisplayList');
        const event = createHarnessEvent(23) as IpcMainInvokeEvent;

        await expect(
            handler(event, '/managed/sample.pdf', {
                expectedDocumentRevisionToken: 'drt1:rev-2',
                pageNumber: 2,
            }),
        ).resolves.toEqual({ commands: SAMPLE_COMMANDS });
        expect(mocks.handlePdfPageDisplayList).toHaveBeenCalledWith(
            {
                sender: event.sender,
                senderId: 23,
                senderFrame: event.senderFrame,
            },
            '/managed/sample.pdf',
            {
                expectedDocumentRevisionToken: 'drt1:rev-2',
                pageNumber: 2,
            },
        );

        await expect(
            handler(event, '/managed/sample.pdf', {
                expectedDocumentRevisionToken: 'drt1:rev-2',
                pageNumber: 3,
            }),
        ).resolves.toEqual({ commands: null });

        // Canceling an active IPC invoke aborts the main-operation signal observed by handlePdfPageDisplayList.
        const started = Promise.withResolvers<AbortSignal>();
        mocks.handlePdfPageDisplayList.mockImplementationOnce((context: { senderId: number }, filePath: string) => {
            const operation = registerMainOperation({
                kind: 'abortable-work',
                ownerWebContentsId: context.senderId,
                workingCopyPath: filePath,
                cancel: () => undefined,
            });
            started.resolve(operation.signal);
            return new Promise((_resolve, reject) => {
                operation.signal.addEventListener(
                    'abort',
                    () => {
                        operation.complete();
                        reject(operation.signal.reason);
                    },
                    { once: true },
                );
            });
        });
        const requestId = createRequestId('ipc-invoke');
        const pending = handler(
            event,
            '/managed/sample.pdf',
            {
                expectedDocumentRevisionToken: 'drt1:rev-2',
                pageNumber: 4,
            },
            { [IPC_INVOKE_REQUEST_ID_FIELD]: requestId },
        );
        const signal = await started.promise;
        expect(signal.aborted).toBe(false);
        cancelIpcInvoke(event.sender, requestId);
        expect(signal.aborted).toBe(true);
        await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
    });

    it('propagates AbortSignal cancellation across getDocumentFilesCapability, renderer bridge, and preload client', async () => {
        const reply = Promise.withResolvers<unknown>();
        const ipcRenderer = {
            invoke: vi.fn((_channel: string, ..._args: unknown[]) => reply.promise),
            send: vi.fn(),
            on: vi.fn(),
            removeListener: vi.fn(),
        };
        const preload = createPlatformFeaturePreloadClient(ipcRenderer as never, DOCUMENT_FILES_PLATFORM_FEATURE, {
            savePdfData: vi.fn(),
        });
        const bridgedGetPdfPageDisplayList = vi.fn((path, options) => {
            if (options.signal instanceof AbortSignal) {
                throw new Error('AbortSignal cannot cross contextBridge');
            }
            return preload.getPdfPageDisplayList(path, { ...options }).catch((error: unknown) => {
                throw new Error(error instanceof Error ? error.message : String(error));
            });
        });
        vi.stubGlobal('window', { electronAPI: { documentFiles: { getPdfPageDisplayList: bridgedGetPdfPageDisplayList } } });

        const documentFiles = getDocumentFilesCapability();
        const docRef = requireDocumentRef('/managed/sample.pdf');
        const token = requireDocumentRevisionToken('drt1:abort-display-list');

        // Already-aborted signal never invokes IPC.
        const preAborted = new AbortController();
        preAborted.abort();
        await expect(
            documentFiles.getPdfPageDisplayList(docRef, {
                expectedDocumentRevisionToken: token,
                pageNumber: 1,
                signal: preAborted.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(ipcRenderer.invoke).not.toHaveBeenCalled();

        // Active abort strips signal from wire options and sends ipcInvokeCanceled.
        const controller = new AbortController();
        const pending = documentFiles.getPdfPageDisplayList(docRef, {
            expectedDocumentRevisionToken: token,
            pageNumber: 2,
            signal: controller.signal,
        });
        const aborted = expect(pending).rejects.toMatchObject({ name: 'AbortError' });
        expect(ipcRenderer.invoke).toHaveBeenCalledOnce();
        expect(ipcRenderer.invoke.mock.calls[0]![0]).toBe('pdf:pageDisplayList');
        expect(ipcRenderer.invoke.mock.calls[0]![1]).toBe(docRef);
        expect(ipcRenderer.invoke.mock.calls[0]![2]).toEqual({
            expectedDocumentRevisionToken: token,
            pageNumber: 2,
        });
        const metadata = ipcRenderer.invoke.mock.calls[0]!.at(-1);
        expect(metadata).toEqual({ [IPC_INVOKE_REQUEST_ID_FIELD]: expect.any(String) });

        controller.abort();
        await aborted;
        expect(ipcRenderer.send).toHaveBeenCalledExactlyOnceWith(CORE_IPC_SEND_CHANNELS.ipcInvokeCanceled, metadata);
        reply.reject(new Error('Main work aborted later'));

        // Normal invocation without abort resolves commands cleanly.
        ipcRenderer.invoke.mockResolvedValueOnce({ commands: SAMPLE_COMMANDS });
        await expect(
            documentFiles.getPdfPageDisplayList(docRef, {
                expectedDocumentRevisionToken: token,
                pageNumber: 5,
            }),
        ).resolves.toEqual({ commands: SAMPLE_COMMANDS });
    });
});
