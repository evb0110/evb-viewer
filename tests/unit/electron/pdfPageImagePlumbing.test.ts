import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IpcMainInvokeEvent } from 'electron';
import { MAX_U32 } from '@contracts/browserPageOpsWasm.generated';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { DOCUMENT_FILES_PLATFORM_FEATURE } from '@contracts/documentsPlatformFeature';
import { PDF_PAGE_IMAGE_MAX_PIXELS, type TPdfPageImageRequest } from '@contracts/pdfPageImage';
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
    handlePdfPageImage: vi.fn(),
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
    handlePdfPageImage: mocks.handlePdfPageImage,
}));

const SAMPLE_REQUEST: TPdfPageImageRequest = {
    pageNumber: 4,
    resource: 'Im0',
    width: 2,
    height: 2,
};

const SAMPLE_PIXELS = new Uint8Array([255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]);

describe('getPdfPageImage platform feature plumbing', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.isTrustedIpcInvokeSender.mockReturnValue(true);
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('registers pdf:pageImage on DOCUMENT_FILES_PLATFORM_FEATURE and validates wire codecs', () => {
        const transportEntry = PLATFORM_FEATURE_TRANSPORTS.documentFiles.members.getPdfPageImage;
        expect(transportEntry).toMatchObject({ channel: 'pdf:pageImage' });
        expect(DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.getPdfPageImage).toBe('pdf:pageImage');

        const codec = DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.getPdfPageImage];
        expect(
            codec.decodeArgs([
                '/managed/sample.pdf',
                {
                    expectedDocumentRevisionToken: 'drt1:rev-1',
                    request: SAMPLE_REQUEST,
                },
            ]),
        ).toEqual([
            '/managed/sample.pdf',
            {
                expectedDocumentRevisionToken: 'drt1:rev-1',
                request: SAMPLE_REQUEST,
            },
        ]);

        // Rejects invalid path, revision token, page numbers, resource names, dimensions, pixel budget, and extra request keys.
        expect(() =>
            codec.decodeArgs([
                'relative.pdf',
                {
                    expectedDocumentRevisionToken: 'drt1:rev-1',
                    request: SAMPLE_REQUEST,
                },
            ]),
        ).toThrow();
        expect(() =>
            codec.decodeArgs([
                '/managed/sample.pdf',
                {
                    expectedDocumentRevisionToken: '',
                    request: SAMPLE_REQUEST,
                },
            ]),
        ).toThrow();
        for (const badRequest of [
            { ...SAMPLE_REQUEST, pageNumber: 0 },
            { ...SAMPLE_REQUEST, pageNumber: -1 },
            { ...SAMPLE_REQUEST, pageNumber: 1.5 },
            { ...SAMPLE_REQUEST, pageNumber: Number.NaN },
            { ...SAMPLE_REQUEST, pageNumber: MAX_U32 + 1 },
            { ...SAMPLE_REQUEST, resource: '' },
            { ...SAMPLE_REQUEST, resource: 'x'.repeat(4097) },
            { ...SAMPLE_REQUEST, width: 0 },
            { ...SAMPLE_REQUEST, height: 0 },
            { ...SAMPLE_REQUEST, width: 32_769 },
            { ...SAMPLE_REQUEST, width: 8192, height: 4096 },
            { ...SAMPLE_REQUEST, extra: true },
        ]) {
            expect(() =>
                codec.decodeArgs([
                    '/managed/sample.pdf',
                    {
                        expectedDocumentRevisionToken: 'drt1:rev-1',
                        request: badRequest,
                    },
                ]),
            ).toThrow();
        }

        // Accepts valid RGBA8 pixel buffers and null, rejects empty, unaligned, oversized, non-Uint8Array, and extra keys.
        expect(codec.decodeResult({ pixels: SAMPLE_PIXELS })).toEqual({ pixels: SAMPLE_PIXELS });
        expect(codec.decodeResult({ pixels: null })).toEqual({ pixels: null });
        expect(() => codec.decodeResult({ pixels: new Uint8Array(0) })).toThrow();
        expect(() => codec.decodeResult({ pixels: new Uint8Array(3) })).toThrow();
        expect(() => codec.decodeResult({ pixels: new Uint8Array(PDF_PAGE_IMAGE_MAX_PIXELS * 4 + 4) })).toThrow();
        expect(() => codec.decodeResult({ pixels: [255, 0, 0, 255] })).toThrow();
        expect(() => codec.decodeResult({ pixels: null, extra: true })).toThrow();
    });

    it('dispatches pdf:pageImage through documentsMainBindings to handlePdfPageImage with sender context', async () => {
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

        mocks.handlePdfPageImage.mockResolvedValueOnce({ pixels: SAMPLE_PIXELS }).mockResolvedValueOnce({ pixels: null });

        const handler = getCapturedIpcHandler(handlers, 'pdf:pageImage');
        const event = createHarnessEvent(23) as IpcMainInvokeEvent;

        await expect(
            handler(event, '/managed/sample.pdf', {
                expectedDocumentRevisionToken: 'drt1:rev-2',
                request: SAMPLE_REQUEST,
            }),
        ).resolves.toEqual({ pixels: SAMPLE_PIXELS });
        expect(mocks.handlePdfPageImage).toHaveBeenCalledWith(
            {
                sender: event.sender,
                senderId: 23,
                senderFrame: event.senderFrame,
            },
            '/managed/sample.pdf',
            {
                expectedDocumentRevisionToken: 'drt1:rev-2',
                request: SAMPLE_REQUEST,
            },
        );

        await expect(
            handler(event, '/managed/sample.pdf', {
                expectedDocumentRevisionToken: 'drt1:rev-2',
                request: { ...SAMPLE_REQUEST, pageNumber: 3 },
            }),
        ).resolves.toEqual({ pixels: null });

        // Canceling an active IPC invoke aborts the main-operation signal observed by handlePdfPageImage.
        const started = Promise.withResolvers<AbortSignal>();
        mocks.handlePdfPageImage.mockImplementationOnce((context: { senderId: number }, filePath: string) => {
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
                request: SAMPLE_REQUEST,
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
        const bridgedGetPdfPageImage = vi.fn((path, options) => {
            if (options.signal instanceof AbortSignal) {
                throw new Error('AbortSignal cannot cross contextBridge');
            }
            return preload.getPdfPageImage(path, { ...options }).catch((error: unknown) => {
                throw new Error(error instanceof Error ? error.message : String(error));
            });
        });
        vi.stubGlobal('window', { electronAPI: { documentFiles: { getPdfPageImage: bridgedGetPdfPageImage } } });

        const documentFiles = getDocumentFilesCapability();
        const docRef = requireDocumentRef('/managed/sample.pdf');
        const token = requireDocumentRevisionToken('drt1:abort-page-image');

        // Already-aborted signal never invokes IPC.
        const preAborted = new AbortController();
        preAborted.abort();
        await expect(
            documentFiles.getPdfPageImage(docRef, {
                expectedDocumentRevisionToken: token,
                request: SAMPLE_REQUEST,
                signal: preAborted.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(ipcRenderer.invoke).not.toHaveBeenCalled();

        // Active abort strips signal from wire options and sends ipcInvokeCanceled.
        const controller = new AbortController();
        const pending = documentFiles.getPdfPageImage(docRef, {
            expectedDocumentRevisionToken: token,
            request: SAMPLE_REQUEST,
            signal: controller.signal,
        });
        const aborted = expect(pending).rejects.toMatchObject({ name: 'AbortError' });
        expect(ipcRenderer.invoke).toHaveBeenCalledOnce();
        expect(ipcRenderer.invoke.mock.calls[0]![0]).toBe('pdf:pageImage');
        expect(ipcRenderer.invoke.mock.calls[0]![1]).toBe(docRef);
        expect(ipcRenderer.invoke.mock.calls[0]![2]).toEqual({
            expectedDocumentRevisionToken: token,
            request: SAMPLE_REQUEST,
        });
        const metadata = ipcRenderer.invoke.mock.calls[0]!.at(-1);
        expect(metadata).toEqual({ [IPC_INVOKE_REQUEST_ID_FIELD]: expect.any(String) });

        controller.abort();
        await aborted;
        expect(ipcRenderer.send).toHaveBeenCalledExactlyOnceWith(CORE_IPC_SEND_CHANNELS.ipcInvokeCanceled, metadata);
        reply.reject(new Error('Main work aborted later'));

        // Normal invocation without abort resolves pixels cleanly.
        ipcRenderer.invoke.mockResolvedValueOnce({ pixels: SAMPLE_PIXELS });
        await expect(
            documentFiles.getPdfPageImage(docRef, {
                expectedDocumentRevisionToken: token,
                request: SAMPLE_REQUEST,
            }),
        ).resolves.toEqual({ pixels: SAMPLE_PIXELS });
    });
});
