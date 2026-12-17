import type { TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { wasmMemoryHighWaterBytes } from '@app/platform/browser/loadWasmWithDeadline';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import {
    blobToUint8Array,
    createBrowserPageOpsFailure,
    readBrowserPdfPageCropStatuses,
    runBrowserFingerprint,
    runBrowserPdfOperation,
    toBrowserPageOpsFailure,
    toPdfBlob,
} from '@app/platform/browser-api/browserPdfOperation';
import { loadPdfTileWasm } from '@app/platform/browser-api/loadPdfTileWasm';
import { getErrorMessage } from '@app/utils/error';
import { assertNever } from '@contracts/assertNever';
import {
    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS,
    isBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWorkerRequestMap,
    type IBrowserPageOpsWorkerResultMap,
    type IBrowserPdfCombineCatalog,
    type IBrowserPdfConformanceFacts,
} from '@contracts/browserPageOpsWorker';
import { decodeBrowserPdfCatalog } from '@contracts/browserPdfCatalog';
import { normalizePdfNativeTextBoxAppearanceRequest, PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS } from '@contracts/nativePdfMutations';
import { PdfPageOpsCapabilityError } from '@contracts/pageOpsErrors';
import {
    PDF_PAGE_IMAGE_REPORT_SCHEMA,
    PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    PDF_PAGE_IMAGE_RESULT_SCHEMA,
    PDF_VIEWER_SLICE_MAX_BYTES,
    type TPdfPageTileRequest,
} from '@contracts/pdfPageImage';
import { isMatchingPdfViewerDataResult, PDF_VIEWER_DATA_SCHEMA, PDF_VIEWER_QUERY_SCHEMA } from '@contracts/pdfViewerData';
import { isRecord } from '@contracts/runtimeGuards';
import { isWasmRuntimeError } from '@wasm-runtime/nativeWasmTool';
import {
    encodePdfViewerSliceOptions,
    hasLargeTilePreparation,
    MAX_RETAINED_TILE_OPTIONS,
    openPdfPageTileSession,
    renderPdfPageTile,
    type IPdfPageTileSession,
} from '@wasm-runtime/pdfPageTile';
import * as v from 'valibot';

export { isBrowserPageOpsWasmFailure, type IBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';

export type THostFileWriterType =
    | 'pageStructure'
    | 'printAppearances'
    | 'printLayoutFile'
    | 'splitPagesFile'
    | 'overlayTextFile'
    | 'recompressImages'
    | 'replacePageImages';

type IBrowserPageOpsWasmRequestMap = Omit<IBrowserPageOpsWorkerRequestMap, THostFileWriterType>;
type IBrowserPageOpsWasmResultMap = {
    [K in keyof IBrowserPageOpsWasmRequestMap]: Exclude<IBrowserPageOpsWorkerResultMap[K], IBrowserPageOpsWasmFailure>;
};
type TBrowserPageOpsWasmRequestType = keyof IBrowserPageOpsWasmRequestMap;
type TBrowserPageOpsWasmOperation = {
    [K in TBrowserPageOpsWasmRequestType]: { type: K; payload: IBrowserPageOpsWasmRequestMap[K] };
}[TBrowserPageOpsWasmRequestType];

const MALFORMED_OUTPUT = 'Document engine returned malformed output';

function malformedFailure() {
    return createBrowserPageOpsFailure('invalid-request', MALFORMED_OUTPUT);
}

interface ITileRender {
    readonly id: number | undefined;
    readonly viewerSourceId: number | undefined;
    readonly pageNumber: number;
    readonly options: Uint8Array | undefined;
    session?: IPdfPageTileSession;
}

let activeTileRender: ITileRender | undefined;

export function isTileRenderSource(viewerSourceId: number | undefined) {
    return viewerSourceId !== undefined && activeTileRender?.viewerSourceId === viewerSourceId;
}

export function releaseTileRender(id?: number) {
    if (id === undefined || id === activeTileRender?.id) {
        activeTileRender?.session?.close();
        activeTileRender = undefined;
    }
}

function selectTileRender(
    request: TPdfPageTileRequest,
    id: number | undefined,
    viewerSourceId: number | undefined,
): ITileRender | undefined {
    if (id === undefined && (viewerSourceId === undefined || request.intent !== 'display')) {
        return undefined;
    }
    const options = id === undefined ? encodePdfViewerSliceOptions(request) : undefined;
    const last = activeTileRender;
    if (last && last.id === id && last.viewerSourceId === viewerSourceId && last.pageNumber === request.pageNumber) {
        const prior = last.options;
        if (
            id !== undefined ||
            (options && prior && options.length === prior.length && options.every((byte, index) => byte === prior[index]))
        ) {
            return last;
        }
    }
    return { id, viewerSourceId, pageNumber: request.pageNumber, options };
}

function paintPreparedTile(session: IPdfPageTileSession, request: TPdfPageTileRequest, openingSliceBytes?: number) {
    const wasExpensive = openingSliceBytes === undefined || hasLargeTilePreparation(session, openingSliceBytes);
    const pixels = session.render(request);
    if (
        activeTileRender?.id === undefined &&
        (!wasExpensive || (session.memory?.buffer.byteLength ?? Infinity) > 2 * wasmMemoryHighWaterBytes())
    ) {
        releaseTileRender();
    }
    return pixels;
}

function paintRegion(request: TPdfPageTileRequest, paint: () => Uint8Array<ArrayBuffer>) {
    let pixels: Uint8Array<ArrayBuffer>;
    try {
        pixels = paint();
    } catch (error) {
        return createBrowserPageOpsFailure(
            isWasmRuntimeError(error) ? 'too-large' : 'native-failure',
            `Page tile rendering failed: ${getErrorMessage(error)}`,
        );
    }
    const expectedBytes = request.width * request.height * 4;
    if (!(pixels instanceof Uint8Array) || pixels.byteLength !== expectedBytes) {
        return createBrowserPageOpsFailure('invalid-request', 'Page tile renderer returned malformed output');
    }
    const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, { pixels: toTransferableUint8Array(pixels) }, { abortEarly: true });
    return parsedResult.success
        ? parsedResult.output
        : createBrowserPageOpsFailure('invalid-request', 'Page tile renderer returned malformed output');
}

function buildViewerSlicePayload(request: TPdfPageTileRequest) {
    return {
        intent: request.intent,
        box: request.box,
        layerPolicy: request.layerPolicy,
        layerIntent: request.layerIntent,
        hiddenAnnotationIds: request.hiddenAnnotationIds,
        annotationId: request.annotationId,
        stamp: request.stamp,
        edits: request.edits,
    };
}

/**
 * Renders one PDF page tile by reading its single-page raw slice via `readViewerSlice`
 * in `evb-engine`, then lazily loading `evb-pdf-tile.wasm` (D9 viewer render path)
 * to paint straight-alpha RGBA8 pixels.
 */
async function runRenderPageTile(
    source: Blob,
    request: TPdfPageTileRequest,
    render: ITileRender | undefined,
    signal?: AbortSignal,
): Promise<IBrowserPageOpsWasmResultMap['decodePageImage'] | IBrowserPageOpsWasmFailure> {
    const { output } = await runBrowserPdfOperation(
        {
            operation: 'readViewerSlice',
            pages: [request.pageNumber],
            afterPage: 0,
            payload: buildViewerSlicePayload(request),
        },
        [source],
        signal ? { signal } : undefined,
    );
    if (!output || output.size === 0) {
        return malformedFailure();
    }
    if (output.size > PDF_VIEWER_SLICE_MAX_BYTES) {
        return createBrowserPageOpsFailure('too-large', 'Viewer slice exceeded size limit');
    }
    const slice = await blobToUint8Array(output);
    let tileModule: WebAssembly.Module;
    try {
        tileModule = await loadPdfTileWasm();
    } catch (error) {
        return createBrowserPageOpsFailure(
            error instanceof Error && error.name === 'TimeoutError' ? 'timeout' : 'io',
            `The browser PDF tile renderer could not be loaded: ${getErrorMessage(error)}`,
        );
    }
    return paintRegion(request, () => {
        if (!render || activeTileRender !== render) {
            return renderPdfPageTile(tileModule, slice, request);
        }
        const session = openPdfPageTileSession(tileModule, slice);
        render.session = session;
        return paintPreparedTile(session, request, slice.byteLength);
    });
}

async function runDecodePageImage(
    payload: IBrowserPageOpsWasmRequestMap['decodePageImage'],
    beforeRun?: () => Promise<void>,
    renderId?: number,
    viewerSourceId?: number,
    signal?: AbortSignal,
): Promise<IBrowserPageOpsWasmResultMap['decodePageImage'] | IBrowserPageOpsWasmFailure> {
    const parsedRequest = v.safeParse(PDF_PAGE_IMAGE_REQUEST_SCHEMA, payload.request, { abortEarly: true });
    if (!parsedRequest.success) {
        return createBrowserPageOpsFailure('invalid-request', 'Invalid decodePageImage request');
    }
    const request = parsedRequest.output;
    let render: ITileRender | undefined;
    if (!('resource' in request) && !beforeRun) {
        try {
            render = selectTileRender(request, renderId, viewerSourceId);
        } catch (error) {
            return createBrowserPageOpsFailure(
                'invalid-request',
                error instanceof Error ? getErrorMessage(error) : 'Invalid page tile request',
            );
        }
    }
    const session = render?.session;
    if (session && !('resource' in request)) {
        const result = paintRegion(request, () => paintPreparedTile(session, request));
        if (isBrowserPageOpsWasmFailure(result)) {
            releaseTileRender();
        }
        return result;
    }
    releaseTileRender();
    if (!render?.options || render.options.length <= MAX_RETAINED_TILE_OPTIONS) {
        activeTileRender = render;
    }
    await beforeRun?.();
    if (!('resource' in request)) {
        const result = await runRenderPageTile(payload.source, request, render, signal);
        if (isBrowserPageOpsWasmFailure(result) && render === activeTileRender) {
            releaseTileRender();
        }
        return result;
    }

    const { pageNumber, resource, width, height } = request;
    const maxPixels = width * height;
    const expectedBytes = maxPixels * 4;
    const { output, report } = await runBrowserPdfOperation(
        {
            operation: 'decodePageImageFile',
            afterPage: 0,
            payload: { pageNumber, resource, maxPixels },
        },
        [payload.source],
        signal ? { signal } : undefined,
    );
    const parsedReport = v.safeParse(PDF_PAGE_IMAGE_REPORT_SCHEMA, report.data, { abortEarly: true });
    if (!parsedReport.success) {
        return malformedFailure();
    }
    if (parsedReport.output.status === 'unsupported') {
        return (output?.size ?? 0) === 0 ? { pixels: null } : malformedFailure();
    }
    if (
        parsedReport.output.width !== width ||
        parsedReport.output.height !== height ||
        parsedReport.output.byteLength !== expectedBytes ||
        !output ||
        output.size !== expectedBytes
    ) {
        return malformedFailure();
    }
    const pixels = await blobToUint8Array(output);
    const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, { pixels }, { abortEarly: true });
    return parsedResult.success ? parsedResult.output : malformedFailure();
}

function parseSchemaResult<K extends TBrowserPageOpsWasmRequestType>(
    type: K,
    value: unknown,
): IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure {
    const parsed = v.safeParse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[type], value, { abortEarly: true });
    return parsed.success && !isBrowserPageOpsWasmFailure(parsed.output)
        ? (parsed.output as IBrowserPageOpsWasmResultMap[K])
        : malformedFailure();
}

function ocrVisibilityFlag(payload: IBrowserPageOpsWasmRequestMap['ocrTextVisibility']): string | undefined {
    if (payload.stripEvbOcrIncrement) {
        return 'strip-evb-ocr-increment';
    }
    if (payload.evbOcrTextOnly) {
        return 'evb-ocr-text-only';
    }
    if (payload.withEvbOcrText) {
        return 'with-evb-ocr-text';
    }
    return undefined;
}

async function executeOperation(
    request: TBrowserPageOpsWasmOperation,
    beforeRun?: () => Promise<void>,
    tileRenderId?: number,
    viewerSourceId?: number,
    signal?: AbortSignal,
): Promise<IBrowserPageOpsWasmResultMap[TBrowserPageOpsWasmRequestType] | IBrowserPageOpsWasmFailure> {
    if (request.type === 'decodePageImage') {
        return runDecodePageImage(request.payload, beforeRun, tileRenderId, viewerSourceId, signal);
    }
    await beforeRun?.();
    const runOpts = signal ? { signal } : undefined;

    switch (request.type) {
        case 'readViewerData': {
            const parsedQuery = v.safeParse(PDF_VIEWER_QUERY_SCHEMA, request.payload.query, { abortEarly: true });
            if (!parsedQuery.success) {
                return createBrowserPageOpsFailure('invalid-request', 'Invalid readViewerData query');
            }
            const { report } = await runBrowserPdfOperation(
                { operation: 'readViewerData', afterPage: 0, payload: parsedQuery.output },
                [request.payload.source],
                runOpts,
            );
            const parsed = v.safeParse(PDF_VIEWER_DATA_SCHEMA, report.data, { abortEarly: true });
            if (!parsed.success || !isMatchingPdfViewerDataResult(parsedQuery.output, parsed.output)) {
                return malformedFailure();
            }
            return parsed.output;
        }
        case 'readPageDisplayList': {
            const { report } = await runBrowserPdfOperation(
                { operation: 'readPageDisplayList', pages: [request.payload.pageNumber], afterPage: 0 },
                [request.payload.source],
                runOpts,
            );
            return parseSchemaResult('readPageDisplayList', { commands: report.data });
        }
        case 'getPageGeometry': {
            const { report } = await runBrowserPdfOperation(
                { operation: 'getPageGeometry', pages: [request.payload.pageNumber] },
                [request.payload.source],
                runOpts,
            );
            return parseSchemaResult('getPageGeometry', report.data);
        }
        case 'readPageSizes': {
            const { report } = await runBrowserPdfOperation({ operation: 'readPageSizes' }, [request.payload.source], runOpts);
            return parseSchemaResult('readPageSizes', report.data);
        }
        case 'readPageCropStatuses': {
            return readBrowserPdfPageCropStatuses(request.payload.source, request.payload.pages, signal);
        }
        case 'appendAdmission': {
            const { report } = await runBrowserPdfOperation(
                { operation: 'appendAdmission', afterPage: 0 },
                [request.payload.source],
                runOpts,
            );
            return parseSchemaResult('appendAdmission', report.data);
        }
        case 'parseAnnotations': {
            const { output } = await runBrowserPdfOperation({ operation: 'parseAnnotationsToSink' }, [request.payload.source], runOpts);
            if (!output) {
                return malformedFailure();
            }
            return parseSchemaResult('parseAnnotations', { data: await blobToUint8Array(output) });
        }
        case 'readCatalog': {
            const { report } = await runBrowserPdfOperation({ operation: 'readCatalog' }, [request.payload.source], runOpts);
            const catalog = decodeBrowserPdfCatalog(report.data);
            return catalog ?? malformedFailure();
        }
        case 'conformance': {
            const { report } = await runBrowserPdfOperation({ operation: 'conformance', afterPage: 0 }, [request.payload.source], runOpts);
            return parseSchemaResult('conformance', report.data);
        }
        case 'decrypt': {
            const { output, report } = await runBrowserPdfOperation(
                {
                    operation: 'decryptFile',
                    ...(request.payload.password.length > 0 ? { payload: request.payload.password } : {}),
                },
                [request.payload.source],
                runOpts,
            );
            if (!isRecord(report.data)) {
                return malformedFailure();
            }
            const candidate =
                report.data.outcome === 'rewritten'
                    ? output
                        ? { ...report.data, data: await blobToUint8Array(output) }
                        : null
                    : report.data;
            return parseSchemaResult('decrypt', candidate);
        }
        case 'repairPageTree': {
            const { output, report } = await runBrowserPdfOperation({ operation: 'repairPageTreeFile' }, [request.payload.source], runOpts);
            const tail =
                output && output.size > request.payload.source.size
                    ? await blobToUint8Array(output.slice(request.payload.source.size))
                    : new Uint8Array(0);
            return parseSchemaResult('repairPageTree', { data: tail, pageCount: report.pageCount });
        }
        case 'textBoxAppearance': {
            let normalized: ReturnType<typeof normalizePdfNativeTextBoxAppearanceRequest>;
            try {
                normalized = normalizePdfNativeTextBoxAppearanceRequest(request.payload);
            } catch (error) {
                return createBrowserPageOpsFailure('invalid-request', getErrorMessage(error));
            }
            const { output, report } = await runBrowserPdfOperation({ operation: 'textBoxAppearance', payload: normalized }, [], runOpts);
            if (!output || output.size === 0 || output.size > PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.outputBytes || !isRecord(report.data)) {
                return malformedFailure();
            }
            return parseSchemaResult('textBoxAppearance', {
                ...report.data,
                data: await blobToUint8Array(output),
            });
        }
        case 'printLayout': {
            const source = toPdfBlob(request.payload.data);
            const { output, report } = await runBrowserPdfOperation(
                {
                    operation: 'printLayoutFile',
                    pages: request.payload.pageNumbers,
                    payload: `${request.payload.viewMode} ${request.payload.orientation}`,
                },
                [source],
                runOpts,
            );
            const data = output ? await blobToUint8Array(output) : new Uint8Array(request.payload.data);
            return parseSchemaResult('printLayout', { data, pageCount: report.pageCount, report: report.data });
        }
        case 'sha256SourceFile': {
            return runBrowserFingerprint(request.payload.source, signal);
        }
        case 'ocrTextVisibility': {
            const flag = ocrVisibilityFlag(request.payload);
            const { report } = await runBrowserPdfOperation(
                {
                    operation: 'ocrTextVisibility',
                    afterPage: 0,
                    pages: request.payload.pages,
                    ...(flag ? { payload: flag } : {}),
                },
                [request.payload.source],
                runOpts,
            );
            return parseSchemaResult('ocrTextVisibility', report.data);
        }
        case 'classifyPageImages': {
            const { report } = await runBrowserPdfOperation(
                { operation: 'classifyPageImages', pages: request.payload.pages },
                [request.payload.source],
                runOpts,
            );
            return parseSchemaResult('classifyPageImages', report.data);
        }
        case 'inspectPdfOptimize': {
            const { report } = await runBrowserPdfOperation({ operation: 'inspectPdfOptimize' }, [request.payload.source], runOpts);
            return parseSchemaResult('inspectPdfOptimize', report.data);
        }
        case 'inspectScanCleanupPdf': {
            if (request.payload.closeSession !== undefined) {
                return { pageCount: 0, pages: [] };
            }
            const source = request.payload.source ?? toPdfBlob(request.payload.data);
            const rangePayload = request.payload.pageRange
                ? `range:${request.payload.pageRange.firstPage}:${request.payload.pageRange.lastPage}`
                : undefined;
            const { report } = await runBrowserPdfOperation(
                {
                    operation: 'inspectScanCleanupPdfFile',
                    afterPage: 0,
                    ...(request.payload.pages.length > 0 ? { pages: request.payload.pages } : {}),
                    ...(rangePayload ? { payload: rangePayload } : {}),
                },
                [source],
                runOpts,
            );
            return parseSchemaResult('inspectScanCleanupPdf', report.data);
        }
        case 'renderScanCleanupRaster': {
            const { output, report } = await runBrowserPdfOperation(
                { operation: 'renderScanCleanupRasterFile', afterPage: 0, payload: request.payload.request },
                [request.payload.source],
                runOpts,
            );
            const data = output ? await blobToUint8Array(output) : new Uint8Array(0);
            return parseSchemaResult('renderScanCleanupRaster', { data, report: report.data });
        }
        case 'extractMrcLayer': {
            const { output, report } = await runBrowserPdfOperation(
                { operation: 'extractMrcLayerFile', payload: request.payload.request },
                [request.payload.source],
                runOpts,
            );
            const data = output ? await blobToUint8Array(output) : new Uint8Array(0);
            return parseSchemaResult('extractMrcLayer', { data, report: report.data });
        }
        case 'extractMrcDecoded': {
            const { output, report } = await runBrowserPdfOperation(
                { operation: 'extractMrcDecodedFile', afterPage: 0, payload: request.payload.request },
                [request.payload.source],
                runOpts,
            );
            const data = output ? await blobToUint8Array(output) : new Uint8Array(0);
            return parseSchemaResult('extractMrcDecoded', { data, report: report.data });
        }
        case 'splitPages': {
            const source = toPdfBlob(request.payload.data);
            const { output, report } = await runBrowserPdfOperation(
                { operation: 'splitPagesFile', payload: request.payload.instructions },
                [source],
                runOpts,
            );
            const data = output ? await blobToUint8Array(output) : new Uint8Array(request.payload.data);
            return parseSchemaResult('splitPages', { data, pageCount: report.pageCount, report: report.data });
        }
        case 'overlayText': {
            const target = toPdfBlob(request.payload.data);
            const source = toPdfBlob(request.payload.sourceData);
            const { output, report } = await runBrowserPdfOperation(
                { operation: 'overlayTextFile', payload: request.payload.instructions },
                [target, source],
                runOpts,
            );
            const data = output ? await blobToUint8Array(output) : new Uint8Array(request.payload.data);
            return parseSchemaResult('overlayText', { data, pageCount: report.pageCount, report: report.data });
        }
        default:
            return assertNever(request);
    }
}

/**
 * Runs a browser page operation through `runBrowserEngine` (`pdf-operation` / `fingerprint`).
 * Native engine errors are returned as `IBrowserPageOpsWasmFailure`; aborts and host errors throw.
 */
export async function tryRunBrowserPageOpsWithWasm<K extends TBrowserPageOpsWasmRequestType>(
    type: K,
    payload: IBrowserPageOpsWasmRequestMap[K],
    beforeRun?: () => Promise<void>,
    _observeIdentity?: TObserveWasmIdentity,
    tileRenderId?: number,
    viewerSourceId?: number,
    signal?: AbortSignal,
): Promise<IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure> {
    try {
        return (await executeOperation(
            { type, payload } as TBrowserPageOpsWasmOperation,
            beforeRun,
            tileRenderId,
            viewerSourceId,
            signal,
        )) as IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure;
    } catch (error) {
        const failure = toBrowserPageOpsFailure(error);
        if (failure) {
            return failure;
        }
        throw error;
    }
}

/** Runs a page-ops request and throws any structured failure as `PdfPageOpsCapabilityError`. */
export async function requireBrowserPageOpsWasmResult<T>(operation: string, run: () => Promise<unknown>): Promise<T> {
    const result = await run();
    if (!isBrowserPageOpsWasmFailure(result)) {
        return result as T;
    }
    throw new PdfPageOpsCapabilityError(result.error.code === 'too-large' ? 'too-large' : 'native-failure', result.error.message, {
        operation,
    });
}

export function readPdfCatalog(source: Blob, observeIdentity?: TObserveWasmIdentity): Promise<IBrowserPdfCombineCatalog> {
    return requireBrowserPageOpsWasmResult('catalog inspection', () =>
        tryRunBrowserPageOpsWithWasm('readCatalog', { source }, undefined, observeIdentity),
    );
}

export function readPdfConformance(source: Blob, observeIdentity?: TObserveWasmIdentity): Promise<IBrowserPdfConformanceFacts> {
    return requireBrowserPageOpsWasmResult('conformance inspection', () =>
        tryRunBrowserPageOpsWithWasm('conformance', { source }, undefined, observeIdentity),
    );
}
