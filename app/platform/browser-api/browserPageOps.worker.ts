import { createWasmIdentityObserver, type TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import {
    getPageGeometryFromPdfBytes,
    parsePdfAnnotations,
    readPdfCatalog,
    readPdfConformance,
} from '@app/platform/browser-api/browserPageOpsCore';
import type {
    IBrowserPageOpsWorkerRequest,
    IBrowserPageOpsWorkerResultMap,
    TBrowserPageOpsWorkerRequest,
    TBrowserPageOpsWorkerResponse,
} from '@contracts/browserPageOpsWorker';
import {
    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS,
    getBrowserPageOpsWorkerRequestId,
    parseBrowserPageOpsWorkerRequest,
    TILE_RENDER_RELEASE_SCHEMA,
} from '@contracts/browserPageOpsWorker';
import {
    tryRunBrowserPageOpsWithWasm,
    isBrowserPageOpsWasmFailure,
    releaseTileRender,
} from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import {
    beginPdfPageOpsRequestTelemetry,
    countPdfPageOpsPhysicalRead,
    countPdfPageOpsPhysicalWrite,
    createSyncBlobSource,
    endPdfPageOpsRequestTelemetry,
    inspectScanCleanupPdfFile,
    runPageStructureEdit,
    runPrintAppearances,
    createBoundedMemorySink,
    runAppendedRevisionFile,
    runPrintLayoutFile,
    runScanCleanupPageOpsFile,
    type TPageStructureSink,
} from '@app/platform/browser/pdfPageEngine';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { handlePrecompiledWasmModuleMessage } from '@app/platform/browser/loadWasmWithDeadline';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import { getErrorMessage } from '@app/utils/error';
import { BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES } from '@contracts/browserPageOpsLimits';
import { OPERATION_CODES } from '@contracts/browserPageOpsWasm.generated';
import * as v from 'valibot';
import { WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';

const COPY_CHUNK_BYTES = 1024 * 1024;
const COPY_YIELD_BYTES = 16 * 1024 * 1024;

/**
 * The new revision file at the store path `output`. No other context opens it before the edit is committed,
 * so this worker is its one writer; a file left by an edit that was stopped is overwritten from its start.
 */
async function openStoreSink(output: string): Promise<TPageStructureSink> {
    const handle = await (await opfsFileHandle(output, true)).createSyncAccessHandle();
    handle.truncate(0);
    return {
        write(bytes, at) {
            let written = 0;
            try {
                written = handle.write(bytes, { at });
            } finally {
                countPdfPageOpsPhysicalWrite(written);
            }
            // Chromium throws QuotaExceededError when the store is full; Firefox stores fewer bytes.
            if (written !== bytes.byteLength) {
                throw new DOMException("The browser's storage is full", 'QuotaExceededError');
            }
        },
        read(into, at) {
            let read = 0;
            try {
                read = handle.read(into, { at });
            } finally {
                countPdfPageOpsPhysicalRead(read);
            }
            if (read !== into.byteLength) {
                throw new Error('The written file ended early');
            }
        },
        finish() {
            handle.flush();
            return undefined;
        },
        close: () => handle.close(),
    };
}

async function withOutputSink<TResult>(
    output: string | null,
    memoryLabel: string | undefined,
    run: (sink: TPageStructureSink) => Promise<TResult>,
): Promise<TResult | { status: 'storage-full' }> {
    const sink = output === null ? createBoundedMemorySink(BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES, memoryLabel) : await openStoreSink(output);
    try {
        return await run(sink);
    } catch (error) {
        if (error instanceof DOMException && error.name === 'QuotaExceededError') {
            return { status: 'storage-full' };
        }
        throw error;
    } finally {
        sink.close();
    }
}

function handlePageStructureRequest(
    request: IBrowserPageOpsWorkerRequest<'pageStructure'>,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap['pageStructure']> {
    const { edit, sources, output } = request.payload;
    return withOutputSink(output, 'The page structure output', async (sink) => {
        const reader = new FileReaderSync();
        const result = await runPageStructureEdit(
            edit,
            {
                sources: sources.map((blob) => createSyncBlobSource(blob, reader)),
                sink,
                // Copy stream ranges with bounded FileReaderSync chunks, yielding periodically on huge files.
                async copy(copies) {
                    let copiedSinceYield = 0;
                    for (const { source, from, length, at } of copies) {
                        const blob = sources[source]!;
                        for (let done = 0; done < length; done += COPY_CHUNK_BYTES) {
                            const chunkLength = Math.min(length - done, COPY_CHUNK_BYTES);
                            const bytes = new Uint8Array(reader.readAsArrayBuffer(blob.slice(from + done, from + done + chunkLength)));
                            countPdfPageOpsPhysicalRead(bytes.byteLength);
                            if (bytes.byteLength !== chunkLength) {
                                throw new Error('The document ended before its cross-reference said');
                            }
                            sink.write(bytes, at + done);
                            copiedSinceYield += chunkLength;
                            if (copiedSinceYield >= COPY_YIELD_BYTES) {
                                copiedSinceYield = 0;
                                await new Promise<void>((resolve) => setTimeout(resolve, 0));
                            }
                        }
                    }
                },
            },
            observeIdentity,
        );
        if (isBrowserPageOpsWasmFailure(result)) {
            return result;
        }
        const data = sink.finish(result.length);
        return {
            status: 'written' as const,
            ...result,
            ...(data ? { data } : {}),
        };
    });
}

/** Composed print sheets written to the store file `output`, or to bounded memory when the store has none. */
function handlePrintLayoutFileRequest(
    request: IBrowserPageOpsWorkerRequest<'printLayoutFile'>,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap['printLayoutFile']> {
    const { output, ...layout } = request.payload;
    return withOutputSink(output, undefined, async (sink) => {
        const result = await runPrintLayoutFile(layout, sink, observeIdentity);
        if (isBrowserPageOpsWasmFailure(result)) {
            return result;
        }
        const data = sink.finish(result.length);
        return { status: 'written' as const, ...result, ...(data ? { data } : {}) };
    });
}

type TAppendedRevisionType = 'recompressImages' | 'replacePageImages';

/**
 * An image pass over its document by range: the revision it appends is written to the store file `output`, or
 * kept in bounded memory when the store has none. A full store answers `storage-full` with the file left to its
 * caller to discard.
 */
function handleAppendedRevisionRequest(
    request: IBrowserPageOpsWorkerRequest<TAppendedRevisionType>,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap[TAppendedRevisionType]> {
    return withOutputSink(request.payload.output, 'The appended revision', async (sink) => {
        const result = await runAppendedRevisionFile(
            request.type === 'recompressImages'
                ? {
                      operation: OPERATION_CODES.recompressImagesFile,
                      source: request.payload.source,
                      instructions: request.payload.instructions,
                  }
                : {
                      operation: OPERATION_CODES.replacePageImagesFile,
                      source: request.payload.source,
                      attachments: request.payload.replacementPdfs,
                      instructions: request.payload.instructions,
                  },
            sink,
            observeIdentity,
        );
        if (isBrowserPageOpsWasmFailure(result)) {
            return result;
        }
        const data = sink.finish(result.length);
        const parsed = v.safeParse(
            BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[request.type],
            { status: 'written', ...result, ...(data ? { data: data.subarray(0, result.length) } : {}) },
            { abortEarly: true },
        );
        return parsed.success
            ? parsed.output
            : {
                  status: 'failed' as const,
                  error: { code: 'invalid-request' as const, message: 'Page operation WASM returned malformed output' },
              };
    });
}

/**
 * Scan Cleanup's file-backed split or overlay, written to the store file `output`, or to bounded memory when
 * the store has none. An output appended to its first source holds only what follows that source.
 */
function handleScanCleanupPageOpsFileRequest(
    request: IBrowserPageOpsWorkerRequest<'splitPagesFile' | 'overlayTextFile'>,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap['splitPagesFile' | 'overlayTextFile']> {
    return withOutputSink(request.payload.output, 'The scan cleanup output', async (sink) => {
        const result =
            request.type === 'splitPagesFile'
                ? await runScanCleanupPageOpsFile(
                      OPERATION_CODES.splitPagesFile,
                      [request.payload.source],
                      request.payload.instructions,
                      sink,
                      observeIdentity,
                  )
                : await runScanCleanupPageOpsFile(
                      OPERATION_CODES.overlayTextFile,
                      [request.payload.target, request.payload.source],
                      request.payload.instructions,
                      sink,
                      observeIdentity,
                  );
        if (isBrowserPageOpsWasmFailure(result)) {
            return result;
        }
        const data = sink.finish(result.length - result.appendedTo);
        return { status: 'written' as const, ...result, ...(data ? { data } : {}) };
    });
}

let activeTileRenderViewerSourceId: number | undefined;

async function handleRequest(request: TBrowserPageOpsWorkerRequest, observeIdentity?: TObserveWasmIdentity) {
    const isSameDocumentViewerRead =
        (request.type === 'readViewerData' || request.type === 'readPageDisplayList') &&
        request.viewerSourceId !== undefined &&
        request.viewerSourceId === activeTileRenderViewerSourceId;
    if (request.type !== 'decodePageImage' && !isSameDocumentViewerRead) {
        activeTileRenderViewerSourceId = undefined;
        releaseTileRender();
    }
    if (request.type === 'decodePageImage') {
        activeTileRenderViewerSourceId = request.viewerSourceId;
    }
    switch (request.type) {
        case 'printAppearances':
            return runPrintAppearances(request.payload.source, observeIdentity);
        case 'textBoxAppearance':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'decrypt':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'printLayout':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'repairPageTree':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'splitPages':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'renderScanCleanupRaster':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'extractMrcLayer':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'extractMrcDecoded':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'overlayText':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'readPageSizes':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'readPageCropStatuses':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'readPageDisplayList':
            return tryRunBrowserPageOpsWithWasm(
                request.type,
                request.payload,
                undefined,
                observeIdentity,
                undefined,
                request.viewerSourceId,
            );
        case 'readViewerData':
            return tryRunBrowserPageOpsWithWasm(
                request.type,
                request.payload,
                undefined,
                observeIdentity,
                undefined,
                request.viewerSourceId,
            );
        case 'appendAdmission':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'ocrTextVisibility':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'classifyPageImages':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'inspectPdfOptimize':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'sha256SourceFile':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'decodePageImage':
            return tryRunBrowserPageOpsWithWasm(
                request.type,
                request.payload,
                undefined,
                observeIdentity,
                request.tileRenderId,
                request.viewerSourceId,
            );
        case 'inspectScanCleanupPdf':
            if (request.payload.source !== undefined || request.payload.closeSession !== undefined) {
                return inspectScanCleanupPdfFile(
                    {
                        ...(request.payload.source === undefined ? {} : { source: request.payload.source }),
                        pages: request.payload.pages,
                        ...(request.payload.pageRange === undefined ? {} : { pageRange: request.payload.pageRange }),
                        ...(request.payload.sessionId === undefined ? {} : { sessionId: request.payload.sessionId }),
                        ...(request.payload.closeSession === undefined ? {} : { closeSession: request.payload.closeSession }),
                    },
                    observeIdentity,
                );
            }
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'pageStructure':
            return handlePageStructureRequest(request, observeIdentity);
        case 'getPageGeometry':
            return getPageGeometryFromPdfBytes(request.payload.source, request.payload.pageNumber, observeIdentity);
        case 'parseAnnotations':
            return parsePdfAnnotations(request.payload.source, observeIdentity);
        case 'readCatalog':
            return readPdfCatalog(request.payload.source, observeIdentity);
        case 'conformance':
            return readPdfConformance(request.payload.source, observeIdentity);
        case 'printLayoutFile':
            return handlePrintLayoutFileRequest(request, observeIdentity);
        case 'recompressImages':
        case 'replacePageImages':
            return handleAppendedRevisionRequest(request, observeIdentity);
        case 'splitPagesFile':
        case 'overlayTextFile':
            return handleScanCleanupPageOpsFileRequest(request, observeIdentity);
    }
}

self.addEventListener('message', async (event: MessageEvent<unknown>) => {
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
    if (v.is(TILE_RENDER_RELEASE_SCHEMA, event.data)) {
        activeTileRenderViewerSourceId = undefined;
        releaseTileRender(event.data.id);
        return;
    }
    const request = parseBrowserPageOpsWorkerRequest(event.data);
    let engineSha256: string | undefined;
    let requestTelemetry: WasmJobCollector | null = null;
    const postResponse = (message: Record<string, unknown> & { ok: boolean }, transfer: Transferable[] = []) => {
        requestTelemetry?.end('executeMs');
        self.postMessage(
            {
                ...message,
                ...(message.ok && engineSha256 ? { engineSha256 } : {}),
                ...(requestTelemetry ? { telemetry: requestTelemetry.summary() } : {}),
            },
            transfer,
        );
    };
    if (request === null) {
        const id = getBrowserPageOpsWorkerRequestId(event.data);
        if (id !== null) {
            postResponse({
                id,
                ok: false,
                error: 'Invalid browser page operation worker request',
            } satisfies TBrowserPageOpsWorkerResponse);
        }
        return;
    }

    requestTelemetry = new WasmJobCollector();
    beginPdfPageOpsRequestTelemetry(requestTelemetry);
    requestTelemetry.begin('executeMs');
    try {
        const identity = createWasmIdentityObserver(request.requireEngineIdentity === true);
        const data = await handleRequest(request, identity.observe);
        engineSha256 = identity.finish(data);
        if (typeof data === 'object' && data !== null && !isBrowserPageOpsWasmFailure(data)) {
            const bufferKey =
                'data' in data && data.data instanceof Uint8Array
                    ? 'data'
                    : 'pixels' in data && data.pixels instanceof Uint8Array
                      ? 'pixels'
                      : null;
            if (bufferKey !== null) {
                const transferable = toTransferableUint8Array(Reflect.get(data, bufferKey) as Uint8Array);
                postResponse(
                    {
                        id: request.id,
                        type: request.type,
                        ok: true,
                        data: {
                            ...data,
                            [bufferKey]: transferable,
                        },
                    },
                    [transferable.buffer],
                );
                return;
            }
        }
        postResponse({
            id: request.id,
            type: request.type,
            ok: true,
            data,
        });
    } catch (error) {
        const errorName =
            typeof error === 'object' && error !== null && typeof Reflect.get(error, 'name') === 'string'
                ? (Reflect.get(error, 'name') as string)
                : undefined;
        const errorCode =
            typeof error === 'object' && error !== null && typeof Reflect.get(error, 'code') === 'string'
                ? (Reflect.get(error, 'code') as string)
                : undefined;
        const envelopeCode =
            errorCode && errorCode.length > 0
                ? errorCode
                : errorName && errorName !== 'Error' && errorName.length > 0
                  ? errorName
                  : undefined;
        const message = getErrorMessage(error);
        postResponse({
            id: request.id,
            ok: false,
            error: message,
            ...(envelopeCode
                ? {
                      errorEnvelope: {
                          code: envelopeCode,
                          message,
                          ...(errorName && errorName !== 'Error' ? { details: { name: errorName } } : {}),
                      },
                  }
                : {}),
        });
    } finally {
        endPdfPageOpsRequestTelemetry();
        if (request.type === 'decrypt') {
            request.payload.password = '';
        }
    }
});
