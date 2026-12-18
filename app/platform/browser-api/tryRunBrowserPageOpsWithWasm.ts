import type { TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { wasmMemoryHighWaterBytes } from '@app/platform/browser/loadWasmWithDeadline';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import {
    blobToUint8Array,
    createBrowserPageOpsFailure,
    runBrowserPdfOperation,
    toBrowserPageOpsFailure,
} from '@app/platform/browser-api/browserPdfOperation';
import { BrowserPageOpsWorkerUnavailableError } from '@app/platform/browser-api/browserPageOpsWorkerUnavailableError';
import { releasePdfPageTileWorkerSession, renderPdfPageTileInWorker } from '@app/platform/browser-api/browserPdfTileWorkerClient';
import { canUseBrowserWorker } from '@app/platform/browser-api/browserWorkerClient';
import { loadPdfTileWasm } from '@app/platform/browser-api/loadPdfTileWasm';
import { getErrorMessage } from '@app/utils/error';
import { assertNever } from '@contracts/assertNever';
import {
    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS,
    isBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWorkerRequestMap,
    type IBrowserPageOpsWorkerResultMap,
} from '@contracts/browserPageOpsWorker';
import { decodeBrowserPdfCatalog } from '@contracts/browserPdfCatalog';
import { normalizePdfNativeTextBoxAppearanceRequest, PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS } from '@contracts/nativePdfMutations';
import {
    PDF_PAGE_IMAGE_REPORT_SCHEMA,
    PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    PDF_PAGE_IMAGE_RESULT_SCHEMA,
    PDF_VIEWER_SLICE_MAX_BYTES,
    resolvePdfPageImageEffectiveDimensions,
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

export type THostFileWriterType = 'pageStructure' | 'printLayoutFile';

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
    readonly retainKey: string;
    inWorker?: boolean;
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
    releasePdfPageTileWorkerSession(id);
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
    const retainKey =
        id !== undefined
            ? `id:${id}:${request.pageNumber}`
            : `src:${viewerSourceId}:${request.pageNumber}:${JSON.stringify(buildViewerSlicePayload(request))}`;
    return { id, viewerSourceId, pageNumber: request.pageNumber, options, retainKey };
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

function validateTilePixels(
    request: TPdfPageTileRequest,
    pixels: Uint8Array,
): IBrowserPageOpsWasmResultMap['decodePageImage'] | IBrowserPageOpsWasmFailure {
    const expectedBytes = request.width * request.height * 4;
    if (!(pixels instanceof Uint8Array) || pixels.byteLength !== expectedBytes) {
        return createBrowserPageOpsFailure('invalid-request', 'Page tile renderer returned malformed output');
    }
    const parsedResult = v.safeParse(PDF_PAGE_IMAGE_RESULT_SCHEMA, { pixels: toTransferableUint8Array(pixels) }, { abortEarly: true });
    return parsedResult.success
        ? parsedResult.output
        : createBrowserPageOpsFailure('invalid-request', 'Page tile renderer returned malformed output');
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
    return validateTilePixels(request, pixels);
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
    useWorker: boolean,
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
    if (useWorker) {
        const retain = render && activeTileRender === render ? { key: render.retainKey, id: render.id } : undefined;
        const workerOutcome = await renderPdfPageTileInWorker(request, {
            slice: output,
            retain,
            signal,
        });
        switch (workerOutcome.status) {
            case 'ok': {
                const validated = validateTilePixels(request, workerOutcome.pixels);
                if (!isBrowserPageOpsWasmFailure(validated) && render && activeTileRender === render) {
                    if (workerOutcome.retained) {
                        render.inWorker = true;
                    } else {
                        activeTileRender = undefined;
                    }
                }
                return validated;
            }
            case 'failed':
                return createBrowserPageOpsFailure(workerOutcome.error.code, workerOutcome.error.message);
            case 'miss':
                return malformedFailure();
            default:
                return assertNever(workerOutcome);
        }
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
    requireWorker = false,
): Promise<IBrowserPageOpsWasmResultMap['decodePageImage'] | IBrowserPageOpsWasmFailure> {
    const parsedRequest = v.safeParse(PDF_PAGE_IMAGE_REQUEST_SCHEMA, payload.request, { abortEarly: true });
    if (!parsedRequest.success) {
        return createBrowserPageOpsFailure('invalid-request', 'Invalid decodePageImage request');
    }
    const request = parsedRequest.output;
    if (!('resource' in request)) {
        const useWorker = canUseBrowserWorker();
        if (requireWorker && !useWorker) {
            throw new BrowserPageOpsWorkerUnavailableError('Browser PDF tile worker is unavailable');
        }
        let render: ITileRender | undefined;
        if (!beforeRun) {
            try {
                render = selectTileRender(request, renderId, viewerSourceId);
            } catch (error) {
                return createBrowserPageOpsFailure(
                    'invalid-request',
                    error instanceof Error ? getErrorMessage(error) : 'Invalid page tile request',
                );
            }
        }
        if (useWorker && render?.inWorker) {
            const hitOutcome = await renderPdfPageTileInWorker(request, {
                retain: { key: render.retainKey, id: render.id },
                signal,
            });
            switch (hitOutcome.status) {
                case 'ok': {
                    const validated = validateTilePixels(request, hitOutcome.pixels);
                    if (isBrowserPageOpsWasmFailure(validated)) {
                        releaseTileRender();
                    } else if (!hitOutcome.retained && activeTileRender === render) {
                        activeTileRender = undefined;
                    }
                    return validated;
                }
                case 'failed':
                    releaseTileRender();
                    return createBrowserPageOpsFailure(hitOutcome.error.code, hitOutcome.error.message);
                case 'miss':
                    break;
                default:
                    return assertNever(hitOutcome);
            }
        }
        const session = render?.session;
        if (!useWorker && session) {
            const result = paintRegion(request, () => paintPreparedTile(session, request));
            if (isBrowserPageOpsWasmFailure(result)) {
                releaseTileRender();
            }
            return result;
        }
        if (render) {
            render.inWorker = false;
        }
        releaseTileRender();
        if (!render?.options || render.options.length <= MAX_RETAINED_TILE_OPTIONS) {
            activeTileRender = render;
        }
        await beforeRun?.();
        let result: IBrowserPageOpsWasmResultMap['decodePageImage'] | IBrowserPageOpsWasmFailure;
        try {
            result = await runRenderPageTile(payload.source, request, render, useWorker, signal);
        } catch (error) {
            if (render === activeTileRender) {
                releaseTileRender();
            }
            throw error;
        }
        if (isBrowserPageOpsWasmFailure(result) && render === activeTileRender) {
            releaseTileRender();
        }
        return result;
    }

    releaseTileRender();
    await beforeRun?.();

    const { pageNumber, resource, width, height, targetWidth, targetHeight } = request;
    const { width: effectiveWidth, height: effectiveHeight } = resolvePdfPageImageEffectiveDimensions(request);
    const maxPixels = width * height;
    const expectedBytes = effectiveWidth * effectiveHeight * 4;
    const { output, report } = await runBrowserPdfOperation(
        {
            operation: 'decodePageImageFile',
            afterPage: 0,
            payload: {
                pageNumber,
                resource,
                maxPixels,
                ...(targetWidth === undefined ? {} : { targetWidth }),
                ...(targetHeight === undefined ? {} : { targetHeight }),
            },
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
        parsedReport.output.width !== effectiveWidth ||
        parsedReport.output.height !== effectiveHeight ||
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
    requireWorker = false,
): Promise<IBrowserPageOpsWasmResultMap[TBrowserPageOpsWasmRequestType] | IBrowserPageOpsWasmFailure> {
    if (request.type === 'decodePageImage') {
        return runDecodePageImage(request.payload, beforeRun, tileRenderId, viewerSourceId, signal, requireWorker);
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
        default:
            return assertNever(request);
    }
}

/**
 * Runs a browser page operation through `runBrowserEngine` (`pdf-operation`).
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
    requireWorker = false,
): Promise<IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure> {
    try {
        return (await executeOperation(
            { type, payload } as TBrowserPageOpsWasmOperation,
            beforeRun,
            tileRenderId,
            viewerSourceId,
            signal,
            requireWorker,
        )) as IBrowserPageOpsWasmResultMap[K] | IBrowserPageOpsWasmFailure;
    } catch (error) {
        const failure = toBrowserPageOpsFailure(error);
        if (failure) {
            return failure;
        }
        throw error;
    }
}
