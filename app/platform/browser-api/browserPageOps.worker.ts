import {createWasmIdentityObserver, type TObserveWasmIdentity} from '@app/platform/browser/wasmEngineIdentity';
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
} from '@contracts/browserPageOpsWorker';
import {tryRunBrowserPageOpsWithWasm, isBrowserPageOpsWasmFailure} from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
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
import {opfsFileHandle} from '@app/platform/browser/opfsFileHandle';
import {handlePrecompiledWasmModuleMessage} from '@app/platform/browser/loadWasmWithDeadline';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {getErrorMessage} from '@app/utils/error';
import {BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES} from '@contracts/browserPageOpsLimits';
import {OPERATION_CODES} from '@contracts/browserPageOpsWasm.generated';
import * as v from 'valibot';
import {WasmJobCollector} from '@wasm-runtime/wasmJobTelemetry';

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
                written = handle.write(bytes, {at});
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
                read = handle.read(into, {at});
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

async function handlePageStructureRequest(
    request: IBrowserPageOpsWorkerRequest<'pageStructure'>,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap['pageStructure']> {
    const {edit, sources, output} = request.payload;
    const sink =
        output === null
            ? createBoundedMemorySink(BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES, 'The page structure output')
            : await openStoreSink(output);
    try {
        const reader = new FileReaderSync();
        const result = await runPageStructureEdit(
            edit,
            {
                sources: sources.map((blob) => createSyncBlobSource(blob, reader)),
                sink,
                // Copy stream ranges with bounded FileReaderSync chunks, yielding periodically on huge files.
                async copy(copies) {
                    let copiedSinceYield = 0;
                    for (const {source, from, length, at} of copies) {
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
            status: 'written',
            ...result,
            ...(data ? {data} : {}),
        };
    } catch (error) {
        if (error instanceof DOMException && error.name === 'QuotaExceededError') {
            return {status: 'storage-full'};
        }
        throw error;
    } finally {
        sink.close();
    }
}

/** Composed print sheets written to the store file `output`, or to bounded memory when the store has none. */
async function handlePrintLayoutFileRequest(
    request: IBrowserPageOpsWorkerRequest<'printLayoutFile'>,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap['printLayoutFile']> {
    const {output, ...layout} = request.payload;
    const sink = output === null ? createBoundedMemorySink(BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES) : await openStoreSink(output);
    try {
        const result = await runPrintLayoutFile(layout, sink, observeIdentity);
        if (isBrowserPageOpsWasmFailure(result)) {
            return result;
        }
        const data = sink.finish(result.length);
        return {status: 'written', ...result, ...(data ? {data} : {})};
    } catch (error) {
        if (error instanceof DOMException && error.name === 'QuotaExceededError') {
            return {status: 'storage-full'};
        }
        throw error;
    } finally {
        sink.close();
    }
}

type TAppendedRevisionType = 'recompressImages' | 'replacePageImages';

/**
 * An image pass over its document by range: the revision it appends is written to the store file `output`, or
 * kept in bounded memory when the store has none. A full store answers `storage-full` with the file left to its
 * caller to discard.
 */
async function handleAppendedRevisionRequest(
    request: IBrowserPageOpsWorkerRequest<TAppendedRevisionType>,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap[TAppendedRevisionType]> {
    const {output} = request.payload;
    const sink =
        output === null ? createBoundedMemorySink(BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES, 'The appended revision') : await openStoreSink(output);
    try {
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
            {status: 'written', ...result, ...(data ? {data: data.subarray(0, result.length)} : {})},
            {abortEarly: true},
        );
        return parsed.success
            ? parsed.output
            : {status: 'failed', error: {code: 'invalid-request', message: 'Page operation WASM returned malformed output'}};
    } catch (error) {
        if (error instanceof DOMException && error.name === 'QuotaExceededError') {
            return {status: 'storage-full'};
        }
        throw error;
    } finally {
        sink.close();
    }
}

/**
 * Scan Cleanup's file-backed split or overlay, written to the store file `output`, or to bounded memory when
 * the store has none. An output appended to its first source holds only what follows that source.
 */
async function handleScanCleanupPageOpsFileRequest(
    request: IBrowserPageOpsWorkerRequest<'splitPagesFile' | 'overlayTextFile'>,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserPageOpsWorkerResultMap['splitPagesFile' | 'overlayTextFile']> {
    const {output} = request.payload;
    const sink =
        output === null
            ? createBoundedMemorySink(BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES, 'The scan cleanup output')
            : await openStoreSink(output);
    try {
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
        return {status: 'written', ...result, ...(data ? {data} : {})};
    } catch (error) {
        if (error instanceof DOMException && error.name === 'QuotaExceededError') {
            return {status: 'storage-full'};
        }
        throw error;
    } finally {
        sink.close();
    }
}

const WASM_WRITER_REQUEST_TYPES = [
    'textBoxAppearance',
    'decrypt',
    'printLayout',
    'printAppearances',
    'repairPageTree',
    'splitPages',
    'renderScanCleanupRaster',
    'extractMrcLayer',
    'extractMrcDecoded',
    'overlayText',
] as const;
type TWasmWriterRequestType = (typeof WASM_WRITER_REQUEST_TYPES)[number];

/** Writers whose result carries bytes or a typed failure from the engine. */
function isWasmWriterRequest(
    request: TBrowserPageOpsWorkerRequest,
): request is Extract<TBrowserPageOpsWorkerRequest, {type: TWasmWriterRequestType}> {
    return (WASM_WRITER_REQUEST_TYPES as readonly string[]).includes(request.type);
}

async function handleRequest(request: TBrowserPageOpsWorkerRequest, observeIdentity?: TObserveWasmIdentity) {
    if (request.type === 'printAppearances') {
        return runPrintAppearances(request.payload.source, observeIdentity);
    }
    if (isWasmWriterRequest(request)) {
        return tryRunBrowserPageOpsWithWasm(request.type, request.payload as never, undefined, observeIdentity);
    }
    switch (request.type) {
        case 'readPageSizes':
        case 'readPageCropStatuses':
        case 'appendAdmission':
        case 'ocrTextVisibility':
        case 'classifyPageImages':
        case 'inspectPdfOptimize':
        case 'sha256SourceFile':
            return tryRunBrowserPageOpsWithWasm(request.type, request.payload, undefined, observeIdentity);
        case 'inspectScanCleanupPdf':
            if (request.payload.source !== undefined || request.payload.closeSession !== undefined) {
                return inspectScanCleanupPdfFile(
                    {
                        ...(request.payload.source === undefined ? {} : {source: request.payload.source}),
                        pages: request.payload.pages,
                        ...(request.payload.pageRange === undefined ? {} : {pageRange: request.payload.pageRange}),
                        ...(request.payload.sessionId === undefined ? {} : {sessionId: request.payload.sessionId}),
                        ...(request.payload.closeSession === undefined ? {} : {closeSession: request.payload.closeSession}),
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
    const request = parseBrowserPageOpsWorkerRequest(event.data);
    let engineSha256: string | undefined;
    let requestTelemetry: WasmJobCollector | null = null;
    const postResponse = (message: Record<string, unknown> & {ok: boolean}, transfer: Transferable[] = []) => {
        requestTelemetry?.end('executeMs');
        self.postMessage(
            {
                ...message,
                ...(message.ok && engineSha256 ? {engineSha256} : {}),
                ...(requestTelemetry ? {telemetry: requestTelemetry.summary()} : {}),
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
        if (isWasmWriterRequest(request)) {
            const response = {
                id: request.id,
                type: request.type,
                ok: true,
                data,
            } as TBrowserPageOpsWorkerResponse;
            if (isBrowserPageOpsWasmFailure(data) || !('data' in data) || !(data.data instanceof Uint8Array)) {
                postResponse(response);
            } else {
                // A scan raster arrives framed as the P6 PPM its engine wrote; an MRC layer as its file.
                const result = data as Exclude<
                    IBrowserPageOpsWorkerResultMap[TWasmWriterRequestType],
                    {status: 'failed'} | {outcome: 'opened'}
                >;
                const transferableData = toTransferableUint8Array(result.data);
                postResponse(
                    {
                        ...response,
                        data: {
                            ...result,
                            data: transferableData,
                        },
                    },
                    [transferableData.buffer],
                );
            }
            return;
        }
        if (request.type === 'pageStructure') {
            const result = data as IBrowserPageOpsWorkerResultMap['pageStructure'];
            const bytes = result.status === 'written' && result.data ? toTransferableUint8Array(result.data) : null;
            postResponse(
                {
                    id: request.id,
                    type: request.type,
                    ok: true,
                    data: bytes ? {...result, data: bytes} : result,
                },
                bytes ? [bytes.buffer] : [],
            );
            return;
        }
        if (
            request.type === 'printLayoutFile' ||
            request.type === 'recompressImages' ||
            request.type === 'replacePageImages' ||
            request.type === 'splitPagesFile' ||
            request.type === 'overlayTextFile'
        ) {
            const result = data as IBrowserPageOpsWorkerResultMap[
                'printLayoutFile' | TAppendedRevisionType | 'splitPagesFile' | 'overlayTextFile'];
            const bytes = result.status === 'written' && result.data ? toTransferableUint8Array(result.data) : null;
            postResponse(
                {id: request.id, type: request.type, ok: true, data: bytes ? {...result, data: bytes} : result},
                bytes ? [bytes.buffer] : [],
            );
            return;
        }
        if (request.type === 'parseAnnotations') {
            const transferableData = toTransferableUint8Array((data as IBrowserPageOpsWorkerResultMap['parseAnnotations']).data);
            postResponse(
                {
                    id: request.id,
                    type: request.type,
                    ok: true,
                    data: {data: transferableData},
                } satisfies TBrowserPageOpsWorkerResponse,
                [transferableData.buffer],
            );
            return;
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
                          ...(errorName && errorName !== 'Error' ? {details: {name: errorName}} : {}),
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
