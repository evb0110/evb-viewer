/// <reference lib="webworker" />

import '@app/platform/legacyBrowserBuiltins';
import { handlePrecompiledWasmModuleMessage } from '@app/platform/browser/loadWasmWithDeadline';
import {
    encodeTiffRgbaStripDeflateWithWasm,
    loadBrowserRasterIoWasmTool,
    registerReadyBrowserRasterIoWasmModule,
} from '@app/platform/browser-api/browserRasterIoWasm';
import {
    BrowserTiffPageBudgetError,
    BrowserTiffSinglePageLimitError,
    BrowserTiffStageCloseError,
    BrowserTiffStageSession,
    type ISeekableOpfsDirectoryHandle,
    type IStagedTiffPart,
} from '@app/platform/browser-api/browserTiffStage';
import { assertNever } from '@contracts/assertNever';
import { parsePrecompiledWasmModuleMessage } from '@contracts/precompiledWasmModule';
import { getErrorMessage } from '@app/utils/error';

declare const self: DedicatedWorkerGlobalScope;

export type TBrowserTiffExportWorkerRequest =
    | {
          id: number;
          type: 'start';
          payload: {
              sessionId: string;
              maxPartByteLength?: number;
              maxPageWorkspaceBytes?: number;
          };
      }
    | {
          id: number;
          type: 'append-page';
          payload: {
              width: number;
              height: number;
              dpiX?: number;
              dpiY?: number;
              rgba: Uint8Array;
          };
      }
    | {
          id: number;
          type: 'finish';
      }
    | {
          id: number;
          type: 'remove-part';
          payload: {
              fileName: string;
          };
      }
    | {
          id: number;
          type: 'cleanup';
      };

export type TBrowserTiffExportWorkerResponse =
    | {
          id: number;
          ok: true;
          available?: boolean;
          createdScratch?: boolean;
          completedPart?: IStagedTiffPart | null;
      }
    | {
          id: number;
          ok: false;
          error: string;
          errorName?: string;
          errorCode?: string;
      };

let activeSession: BrowserTiffStageSession | null = null;

function isUnsupportedStagingError(error: unknown) {
    if (error instanceof DOMException) {
        return error.name === 'NotSupportedError' || error.name === 'SecurityError' || error.name === 'TypeError';
    }
    if (error instanceof Error) {
        return /could not be loaded|cannot run WebAssembly|unavailable|not supported/iu.test(error.message);
    }
    return false;
}

function serializeWorkerError(id: number, error: unknown): TBrowserTiffExportWorkerResponse {
    const errorName = error instanceof Error || error instanceof DOMException ? error.name : undefined;
    let errorCode: string | undefined;
    if (
        error instanceof BrowserTiffPageBudgetError ||
        error instanceof BrowserTiffSinglePageLimitError ||
        error instanceof BrowserTiffStageCloseError
    ) {
        errorCode = error.code;
    }
    return {
        id,
        ok: false,
        error: getErrorMessage(error),
        ...(errorName === undefined ? {} : { errorName }),
        ...(errorCode === undefined ? {} : { errorCode }),
    };
}

async function handleRequest(request: TBrowserTiffExportWorkerRequest): Promise<TBrowserTiffExportWorkerResponse> {
    switch (request.type) {
        case 'start': {
            if (activeSession !== null) {
                await activeSession.cleanup().catch(() => undefined);
                activeSession = null;
            }
            if (typeof navigator === 'undefined' || typeof navigator.storage?.getDirectory !== 'function') {
                return { id: request.id, ok: true, available: false, createdScratch: false };
            }
            let session: BrowserTiffStageSession | null = null;
            try {
                const [rootDirectory, tool] = await Promise.all([
                    navigator.storage.getDirectory() as Promise<ISeekableOpfsDirectoryHandle>,
                    loadBrowserRasterIoWasmTool(),
                ]);
                session = new BrowserTiffStageSession({
                    rootDirectory,
                    sessionId: request.payload.sessionId,
                    compressStrip: (width, height, rgba) => encodeTiffRgbaStripDeflateWithWasm(tool, width, height, rgba),
                    getEncoderMemoryBytes: () => tool.memory.buffer.byteLength,
                    ...(request.payload.maxPartByteLength === undefined ? {} : { maxPartByteLength: request.payload.maxPartByteLength }),
                    ...(request.payload.maxPageWorkspaceBytes === undefined
                        ? {}
                        : { maxPageWorkspaceBytes: request.payload.maxPageWorkspaceBytes }),
                });
                await session.open();
                activeSession = session;
                return { id: request.id, ok: true, available: true, createdScratch: true };
            } catch (error) {
                const createdScratch = session?.hasCreatedScratch === true;
                let cleanupError: unknown = null;
                if (session !== null) {
                    try {
                        await session.cleanup();
                    } catch (err) {
                        cleanupError = err;
                    }
                }
                if (isUnsupportedStagingError(error)) {
                    if (cleanupError !== null && createdScratch) {
                        throw cleanupError;
                    }
                    return { id: request.id, ok: true, available: false, createdScratch };
                }
                throw error;
            }
        }
        case 'append-page': {
            if (activeSession === null) {
                throw new Error('TIFF staging worker session is not active');
            }
            const { completedPart } = await activeSession.appendPage(request.payload);
            return { id: request.id, ok: true, completedPart };
        }
        case 'finish': {
            if (activeSession === null) {
                return { id: request.id, ok: true, completedPart: null };
            }
            const { completedPart } = await activeSession.finish();
            return { id: request.id, ok: true, completedPart };
        }
        case 'remove-part': {
            if (activeSession !== null) {
                await activeSession.removePart(request.payload.fileName);
            }
            return { id: request.id, ok: true };
        }
        case 'cleanup': {
            const session = activeSession;
            activeSession = null;
            if (session !== null) {
                await session.cleanup();
            }
            return { id: request.id, ok: true };
        }
        default:
            return assertNever(request);
    }
}

let queue: Promise<void> = Promise.resolve();

self.addEventListener('message', (event: MessageEvent<unknown>) => {
    const precompiled = parsePrecompiledWasmModuleMessage(event.data);
    if (precompiled !== null) {
        handlePrecompiledWasmModuleMessage(event.data);
        registerReadyBrowserRasterIoWasmModule(precompiled.path, precompiled.module);
        return;
    }
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
    const request = event.data as TBrowserTiffExportWorkerRequest | null;
    if (!request || typeof request !== 'object' || typeof request.id !== 'number' || typeof request.type !== 'string') {
        return;
    }
    queue = queue.then(async () => {
        try {
            const response = await handleRequest(request);
            self.postMessage(response);
        } catch (error) {
            self.postMessage(serializeWorkerError(request.id, error));
        }
    });
});
