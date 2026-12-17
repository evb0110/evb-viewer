import type { FileOperation } from '@contracts/engine.generated';
import { canUseBrowserWorker } from '@app/platform/browser-api/browserWorkerClient';
import type { TBrowserHeavyWorkerPriority } from '@app/platform/browser-api/browserWorkerAdmission';
import {
    blobToUint8Array,
    createBrowserPageOpsFailure,
    isBrowserQuotaExceededError,
    runBrowserPdfOperation,
    toBrowserPageOpsFailure,
} from '@app/platform/browser-api/browserPdfOperation';
import {
    isTileRenderSource,
    releaseTileRender,
    tryRunBrowserPageOpsWithWasm,
    type THostFileWriterType,
} from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import { assertNever } from '@contracts/assertNever';
import {
    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS,
    isBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWorkerRequestMap,
    type IBrowserPageOpsWorkerResultMap,
    type TBrowserPageOpsWorkerRequestType,
} from '@contracts/browserPageOpsWorker';
import * as v from 'valibot';

export { BrowserPageOpsWorkerUnavailableError } from '@app/platform/browser-api/browserPageOpsWorkerUnavailableError';

export function canUseBrowserPageOpsWorker() {
    return canUseBrowserWorker();
}

export interface IRunBrowserPageOpsWorkerRequestOptions {
    signal?: AbortSignal;
    dedicated?: boolean;
    admissionPriority?: TBrowserHeavyWorkerPriority;
    timeoutMs?: number;
    requireWorker?: boolean;
    onEngineIdentity?: (sha256: string) => void;
    transferInput?: boolean;
    multiRegion?: boolean;
}

const viewerSourceIds = new WeakMap<Blob, number>();
let nextRequestId = 1;

function getViewerSourceId(source: Blob) {
    let id = viewerSourceIds.get(source);
    if (id === undefined) {
        id = nextRequestId++;
        viewerSourceIds.set(source, id);
    }
    return id;
}

const tileRenders = new WeakMap<AbortSignal, { source: Blob; id: number }>();

function bindTileRender(signal: AbortSignal, source: Blob): number {
    const existing = tileRenders.get(signal);
    if (existing?.source === source) {
        return existing.id;
    }
    if (existing) {
        releaseTileRender(existing.id);
    }
    const id = nextRequestId++;
    tileRenders.set(signal, { source, id });
    signal.addEventListener(
        'abort',
        () => {
            tileRenders.delete(signal);
            releaseTileRender(id);
        },
        { once: true },
    );
    return id;
}

const PAGE_STRUCTURE_OP = {
    delete: 'deletePages',
    extract: 'extractPages',
    reorder: 'reorderPages',
    insert: 'insertPages',
    merge: 'mergePages',
} as const satisfies Record<IBrowserPageOpsWorkerRequestMap['pageStructure']['edit']['kind'], FileOperation>;

type THostFileWriterRequest = {
    [K in THostFileWriterType]: { type: K; payload: IBrowserPageOpsWorkerRequestMap[K] };
}[THostFileWriterType];

async function runHostFileWriterRequest(
    request: THostFileWriterRequest,
    signal?: AbortSignal,
): Promise<IBrowserPageOpsWorkerResultMap[THostFileWriterType]> {
    try {
        switch (request.type) {
            case 'pageStructure': {
                const { edit, sources, output } = request.payload;
                const result = await runBrowserPdfOperation(
                    {
                        operation: PAGE_STRUCTURE_OP[edit.kind],
                        ...(edit.kind === 'insert' ? { afterPage: edit.afterPage } : {}),
                        ...('pages' in edit ? { pages: edit.pages } : {}),
                    },
                    sources,
                    {
                        ...(signal ? { signal } : {}),
                        ...(output !== null ? { outputPath: output } : {}),
                    },
                );
                const data = output === null && result.output ? await blobToUint8Array(result.output) : undefined;
                return {
                    status: 'written',
                    pageCount: result.report.pageCount,
                    length: result.report.bytes,
                    ...(data ? { data } : {}),
                };
            }
            case 'printAppearances': {
                const result = await runBrowserPdfOperation(
                    { operation: 'printLayoutFile', pages: [], payload: 'single auto' },
                    [request.payload.source],
                    signal ? { signal } : undefined,
                );
                const data =
                    result.output && result.output.size > request.payload.source.size
                        ? await blobToUint8Array(result.output.slice(request.payload.source.size))
                        : new Uint8Array(0);
                const parsed = v.safeParse(
                    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.printAppearances,
                    { data, pageCount: result.report.pageCount, report: result.report.data },
                    { abortEarly: true },
                );
                return parsed.success
                    ? parsed.output
                    : createBrowserPageOpsFailure('invalid-request', 'Document engine returned malformed print appearances output');
            }
            case 'printLayoutFile': {
                const { source, pageNumbers, viewMode, orientation, output } = request.payload;
                const result = await runBrowserPdfOperation(
                    {
                        operation: 'printLayoutFile',
                        pages: pageNumbers,
                        payload: `${viewMode} ${orientation}`,
                    },
                    [source],
                    {
                        ...(signal ? { signal } : {}),
                        ...(output !== null ? { outputPath: output } : {}),
                    },
                );
                const data = output === null && result.output ? await blobToUint8Array(result.output) : undefined;
                const parsed = v.safeParse(
                    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.printLayoutFile,
                    {
                        status: 'written',
                        pageCount: result.report.pageCount,
                        length: result.report.bytes,
                        report: result.report.data,
                        ...(data ? { data } : {}),
                    },
                    { abortEarly: true },
                );
                return parsed.success
                    ? parsed.output
                    : createBrowserPageOpsFailure('invalid-request', 'Document engine returned malformed print layout output');
            }
            case 'recompressImages':
            case 'replacePageImages': {
                const isReplace = request.type === 'replacePageImages';
                const inputs = isReplace ? [request.payload.source, ...request.payload.replacementPdfs] : [request.payload.source];
                const { output } = request.payload;
                const result = await runBrowserPdfOperation(
                    {
                        operation: isReplace ? 'replacePageImagesFile' : 'recompressImagesFile',
                        payload: request.payload.instructions,
                    },
                    inputs,
                    {
                        ...(signal ? { signal } : {}),
                        ...(output !== null ? { outputPath: output } : {}),
                    },
                );
                const data =
                    output === null
                        ? result.output && result.output.size > request.payload.source.size
                            ? await blobToUint8Array(result.output.slice(request.payload.source.size))
                            : new Uint8Array(0)
                        : undefined;
                const length = result.report.appended ? Math.max(0, result.report.bytes - request.payload.source.size) : 0;
                const parsed = v.safeParse(
                    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[request.type],
                    {
                        status: 'written',
                        pageCount: result.report.pageCount,
                        length,
                        report: result.report.data,
                        ...(data ? { data } : {}),
                    },
                    { abortEarly: true },
                );
                return parsed.success
                    ? parsed.output
                    : createBrowserPageOpsFailure('invalid-request', 'Document engine returned malformed output');
            }
            case 'splitPagesFile':
            case 'overlayTextFile': {
                const isOverlay = request.type === 'overlayTextFile';
                const inputs = isOverlay ? [request.payload.target, request.payload.source] : [request.payload.source];
                const { output } = request.payload;
                const result = await runBrowserPdfOperation(
                    {
                        operation: isOverlay ? 'overlayTextFile' : 'splitPagesFile',
                        payload: request.payload.instructions,
                    },
                    inputs,
                    {
                        ...(signal ? { signal } : {}),
                        ...(output !== null ? { outputPath: output } : {}),
                    },
                );
                const data = output === null && result.output ? await blobToUint8Array(result.output) : undefined;
                const parsed = v.safeParse(
                    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS[request.type],
                    {
                        status: 'written',
                        pageCount: result.report.pageCount,
                        length: result.report.bytes,
                        appendedTo: 0,
                        report: result.report.data,
                        ...(data ? { data } : {}),
                    },
                    { abortEarly: true },
                );
                return parsed.success
                    ? parsed.output
                    : createBrowserPageOpsFailure('invalid-request', 'Document engine returned malformed output');
            }
            default:
                return assertNever(request);
        }
    } catch (error) {
        if (isBrowserQuotaExceededError(error)) {
            return { status: 'storage-full' };
        }
        const failure = toBrowserPageOpsFailure(error);
        if (failure) {
            return failure;
        }
        throw error;
    }
}

function isHostFileWriterType(type: TBrowserPageOpsWorkerRequestType): type is THostFileWriterType {
    return (
        type === 'pageStructure' ||
        type === 'printAppearances' ||
        type === 'printLayoutFile' ||
        type === 'splitPagesFile' ||
        type === 'overlayTextFile' ||
        type === 'recompressImages' ||
        type === 'replacePageImages'
    );
}

function throwsOnFailure(type: TBrowserPageOpsWorkerRequestType): boolean {
    return type === 'getPageGeometry' || type === 'parseAnnotations' || type === 'readCatalog' || type === 'conformance';
}

export async function runBrowserPageOpsWorkerRequest<K extends TBrowserPageOpsWorkerRequestType>(
    type: K,
    payload: IBrowserPageOpsWorkerRequestMap[K],
    options: IRunBrowserPageOpsWorkerRequestOptions = {},
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    options.signal?.throwIfAborted();
    if (isHostFileWriterType(type)) {
        releaseTileRender();
        return (await runHostFileWriterRequest(
            { type, payload } as THostFileWriterRequest,
            options.signal,
        )) as IBrowserPageOpsWorkerResultMap[K];
    }

    const viewerSourceId =
        (type === 'readViewerData' || type === 'readPageDisplayList' || type === 'decodePageImage' || type === 'ocrTextVisibility') &&
        'source' in payload &&
        payload.source instanceof Blob
            ? getViewerSourceId(payload.source)
            : undefined;
    const isSameDocumentViewerRead =
        (type === 'readViewerData' || type === 'readPageDisplayList' || type === 'ocrTextVisibility') && isTileRenderSource(viewerSourceId);
    if (type !== 'decodePageImage' && !isSameDocumentViewerRead) {
        releaseTileRender();
    }

    const tileRenderId =
        type === 'decodePageImage' &&
        options.multiRegion &&
        options.signal &&
        !('resource' in (payload as IBrowserPageOpsWorkerRequestMap['decodePageImage']).request)
            ? bindTileRender(options.signal, (payload as IBrowserPageOpsWorkerRequestMap['decodePageImage']).source)
            : undefined;

    const result = await tryRunBrowserPageOpsWithWasm(
        type as Exclude<TBrowserPageOpsWorkerRequestType, THostFileWriterType>,
        payload as IBrowserPageOpsWorkerRequestMap[Exclude<TBrowserPageOpsWorkerRequestType, THostFileWriterType>],
        undefined,
        undefined,
        tileRenderId,
        viewerSourceId,
        options.signal,
    );
    if (throwsOnFailure(type) && isBrowserPageOpsWasmFailure(result)) {
        throw Object.assign(new Error(result.error.message), { code: result.error.code });
    }
    return result as IBrowserPageOpsWorkerResultMap[K];
}
