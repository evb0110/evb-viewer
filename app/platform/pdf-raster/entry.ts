import {
    PDF_RASTER_READY_MESSAGE_TYPE,
    parsePdfRasterMainToRendererMessage,
    parsePdfRasterPortHandshake,
    parsePdfRasterSinkToRendererMessage,
    type IPdfRasterOpenLimits,
    type TPdfRasterAnnotationMode,
    type TPdfRasterFailureCode,
    type TPdfRasterFailureStage,
    type TPdfRasterIntent,
    type TPdfRasterMainToRendererMessage,
    type TPdfRasterRendererToMainMessage,
    type TPdfRasterRendererToSinkMessage,
    type TPdfRasterSinkToRendererMessage,
} from '@contracts/pdfRasterJob';
import {createBrowserPdfBoxRaster, streamBrowserPdfRasterTiles} from '@app/platform/browser-api/public';
import {PdfRasterLayerPolicyUnavailableError, resolvePdfDefaultOptionalContentConfig} from '@app/platform/pdf-raster/layerPolicy';
import pdfjsLib, {AnnotationMode, createPdfjsDocumentOptions, preparePdfjsBrowserRuntime} from '@app/services/pdfjs/runtimeLib';
import type {IPdfDocument, IPdfPage, TPdfPageRenderOptions} from '@app/types/pdfDocument';
import {normalizePdfPageRotation} from '@pdf-core/popplerPageGeometry';

interface IRangeInterval {
    begin: number;
    end: number;
}

class PdfRasterRendererError extends Error {
    readonly stage: TPdfRasterFailureStage;
    readonly code: TPdfRasterFailureCode;

    constructor(stage: TPdfRasterFailureStage, code: TPdfRasterFailureCode, message: string) {
        super(message);
        this.name = 'PdfRasterRendererError';
        this.stage = stage;
        this.code = code;
    }
}

function getErrorMessage(error: unknown) {
    return error instanceof Error ? error.message : String(error);
}

function mapAnnotationMode(mode: TPdfRasterAnnotationMode) {
    switch (mode) {
        case 'disable':
            return AnnotationMode.DISABLE;
        case 'enable':
            return AnnotationMode.ENABLE;
        case 'enable-forms':
            return AnnotationMode.ENABLE_FORMS;
        case 'enable-storage':
            return AnnotationMode.ENABLE_STORAGE;
    }
}

/**
 * Tracks exact unique byte coverage across disjoint/overlapping range reads
 * without allocating memory proportional to sparse offsets (e.g. >4 GiB PDFs).
 */
function addUniqueByteInterval(intervals: IRangeInterval[], begin: number, end: number) {
    if (end <= begin) {
        return 0;
    }
    let added = end - begin;
    const next: IRangeInterval[] = [];
    let mergedBegin = begin;
    let mergedEnd = end;
    let inserted = false;
    for (const current of intervals) {
        if (current.end < mergedBegin) {
            next.push(current);
            continue;
        }
        if (current.begin > mergedEnd) {
            if (!inserted) {
                next.push({begin: mergedBegin, end: mergedEnd});
                inserted = true;
            }
            next.push(current);
            continue;
        }
        const overlapBegin = Math.max(current.begin, begin);
        const overlapEnd = Math.min(current.end, end);
        if (overlapEnd > overlapBegin) {
            added -= overlapEnd - overlapBegin;
        }
        mergedBegin = Math.min(mergedBegin, current.begin);
        mergedEnd = Math.max(mergedEnd, current.end);
    }
    if (!inserted) {
        next.push({begin: mergedBegin, end: mergedEnd});
    }
    intervals.splice(0, intervals.length, ...next);
    return Math.max(0, added);
}

interface IPendingRangeRequest {
    requestId: number;
    offset: number;
    length: number;
    resolve: (bytes: Uint8Array) => void;
    reject: (error: Error) => void;
}

interface IPendingSinkReply {
    match: (message: TPdfRasterSinkToRendererMessage) => boolean;
    resolve: (message: TPdfRasterSinkToRendererMessage) => void;
    reject: (error: Error) => void;
}

interface IPendingPageRelease {
    seq: number;
    blobUrl: string;
    file: File | null;
    pdfPage: IPdfPage;
}

function startPdfRasterRenderer() {
    let boundPort: MessagePort | null = null;
    let boundJob: string | null = null;
    let openedRevision: string | null = null;
    let openedLimits: IPdfRasterOpenLimits | null = null;
    let pdfDocument: IPdfDocument | null = null;
    let activeLoadingTask: ReturnType<typeof pdfjsLib.getDocument> | null = null;
    let activeRangeTransport: {abort: () => void} | null = null;
    let sinkWorker: Worker | null = null;
    let pendingSinkReply: IPendingSinkReply | null = null;
    let pendingRange: IPendingRangeRequest | null = null;
    let rangeQueue: Promise<void> = Promise.resolve();
    let nextRangeRequestId = 1;
    let aggregateReadBytes = 0;
    let uniqueReadBytes = 0;
    const uniqueIntervals: IRangeInterval[] = [];
    let lastSeenSeq = 0;
    let activePageSeq: number | null = null;
    let activePageFailedSeq: number | null = null;
    let activePageController: AbortController | null = null;
    let pendingRelease: IPendingPageRelease | null = null;
    const pdfDefaultLayerConfigCache = new Map<
        TPdfRasterIntent,
        Promise<Awaited<NonNullable<TPdfPageRenderOptions['optionalContentConfigPromise']>>>
    >();
    let closedOrCanceled = false;
    let closingPromise: Promise<void> | null = null;

    function getJobPdfDefaultLayerConfig(intent: TPdfRasterIntent) {
        let cached = pdfDefaultLayerConfigCache.get(intent);
        if (cached === undefined) {
            cached = resolvePdfDefaultOptionalContentConfig(pdfDocument, intent).catch((error) => {
                if (pdfDefaultLayerConfigCache.get(intent) === cached) {
                    pdfDefaultLayerConfigCache.delete(intent);
                }
                throw error;
            });
            pdfDefaultLayerConfigCache.set(intent, cached);
        }
        return cached;
    }

    function raceWithAbort<T>(promise: Promise<T>, signal: AbortSignal): Promise<T> {
        if (signal.aborted) {
            return Promise.reject(signal.reason instanceof Error ? signal.reason : new Error('Aborted'));
        }
        return new Promise<T>((resolve, reject) => {
            const onAbort = () => {
                reject(signal.reason instanceof Error ? signal.reason : new Error('Aborted'));
            };
            signal.addEventListener('abort', onAbort, {once: true});
            promise.then(
                (value) => {
                    signal.removeEventListener('abort', onAbort);
                    resolve(value);
                },
                (error) => {
                    signal.removeEventListener('abort', onAbort);
                    reject(error);
                },
            );
        });
    }

    function postToMain(message: TPdfRasterRendererToMainMessage) {
        if (!boundPort) {
            return;
        }
        try {
            boundPort.postMessage(message);
        } catch {
            // Port may already be closed during teardown.
        }
    }

    function sendFailed(stage: TPdfRasterFailureStage, code: TPdfRasterFailureCode, reason: string, seq?: number) {
        if (!boundJob) {
            return;
        }
        postToMain({
            type: 'failed',
            job: boundJob,
            ...(seq === undefined ? {} : {seq}),
            stage,
            code,
            reason,
        });
    }

    function rejectPendingRange(error: Error) {
        const current = pendingRange;
        pendingRange = null;
        current?.reject(error);
    }

    function rejectPendingSink(error: Error) {
        const current = pendingSinkReply;
        pendingSinkReply = null;
        current?.reject(error);
    }

    function ensureSinkWorker() {
        if (sinkWorker !== null) {
            return sinkWorker;
        }
        const worker = new Worker(new URL('./sink.worker.js', window.location.href), {type: 'module'});
        worker.addEventListener('message', (event: MessageEvent) => {
            const parsed = parsePdfRasterSinkToRendererMessage(event.data);
            if (!parsed) {
                rejectPendingSink(new PdfRasterRendererError('sink', 'INVALID_MESSAGE', 'Invalid reply from OPFS sink worker'));
                return;
            }
            if (parsed.type === 'error') {
                rejectPendingSink(new PdfRasterRendererError(parsed.stage, parsed.code, parsed.reason));
                return;
            }
            if (pendingSinkReply && pendingSinkReply.match(parsed)) {
                const waiter = pendingSinkReply;
                pendingSinkReply = null;
                waiter.resolve(parsed);
            }
        });
        worker.addEventListener('error', (event: ErrorEvent) => {
            rejectPendingSink(new PdfRasterRendererError('sink', 'SINK_FAILED', event.message || 'OPFS sink worker crashed'));
        });
        worker.addEventListener('messageerror', () => {
            rejectPendingSink(new PdfRasterRendererError('sink', 'SINK_FAILED', 'OPFS sink worker message deserialization failed'));
        });
        sinkWorker = worker;
        return worker;
    }

    function sendToSinkAndWait<TType extends TPdfRasterSinkToRendererMessage['type']>(
        message: TPdfRasterRendererToSinkMessage,
        expectedType: TType,
        signal?: AbortSignal,
        transfer: Transferable[] = [],
    ): Promise<Extract<TPdfRasterSinkToRendererMessage, {type: TType}>> {
        if (pendingSinkReply !== null) {
            return Promise.reject(new PdfRasterRendererError('sink', 'INVALID_STATE', 'Concurrent sink worker operation is forbidden'));
        }
        const worker = ensureSinkWorker();
        return new Promise((resolve, reject) => {
            const cleanupAbort = () => {
                signal?.removeEventListener('abort', onAbort);
            };
            const onAbort = () => {
                if (pendingSinkReply?.resolve === wrappedResolve) {
                    pendingSinkReply = null;
                }
                reject(
                    new PdfRasterRendererError(
                        'sink',
                        'CANCELED',
                        signal?.reason instanceof Error ? signal.reason.message : 'Sink operation canceled',
                    ),
                );
            };
            const wrappedResolve = (reply: TPdfRasterSinkToRendererMessage) => {
                cleanupAbort();
                resolve(reply as Extract<TPdfRasterSinkToRendererMessage, {type: TType}>);
            };
            const wrappedReject = (error: Error) => {
                cleanupAbort();
                reject(error);
            };
            if (signal?.aborted) {
                onAbort();
                return;
            }
            signal?.addEventListener('abort', onAbort, {once: true});
            pendingSinkReply = {
                match: (reply) => reply.type === expectedType && reply.job === message.job,
                resolve: wrappedResolve,
                reject: wrappedReject,
            };
            try {
                worker.postMessage(message, transfer);
            } catch (error) {
                pendingSinkReply = null;
                cleanupAbort();
                reject(new PdfRasterRendererError('sink', 'SINK_FAILED', getErrorMessage(error)));
            }
        });
    }

    function requestBoundedRange(offset: number, length: number, docLength: number): Promise<Uint8Array> {
        const execute = (): Promise<Uint8Array> => {
            if (closedOrCanceled || !boundJob || !openedRevision || !openedLimits) {
                return Promise.reject(new PdfRasterRendererError('range', 'CANCELED', 'Job is closed or canceled'));
            }
            if (
                !Number.isSafeInteger(offset) ||
                offset < 0 ||
                !Number.isSafeInteger(length) ||
                length < 1 ||
                length > openedLimits.maxRangeReadBytes ||
                offset + length > docLength
            ) {
                return Promise.reject(
                    new PdfRasterRendererError(
                        'range',
                        'RANGE_OUT_OF_BOUNDS',
                        `Requested range ${offset}..${offset + length} exceeds bounds (length=${docLength}, cap=${openedLimits.maxRangeReadBytes})`,
                    ),
                );
            }
            if (aggregateReadBytes + length > openedLimits.maxAggregateReadBytes) {
                return Promise.reject(
                    new PdfRasterRendererError(
                        'range',
                        'RANGE_LIMIT_EXCEEDED',
                        `Aggregate PDF range reads (${aggregateReadBytes + length}) exceeded limit (${openedLimits.maxAggregateReadBytes})`,
                    ),
                );
            }
            const provisionalIntervals = uniqueIntervals.map((interval) => ({...interval}));
            const deltaUnique = addUniqueByteInterval(provisionalIntervals, offset, offset + length);
            if (uniqueReadBytes + deltaUnique > openedLimits.maxUniqueRangeBytes) {
                return Promise.reject(
                    new PdfRasterRendererError(
                        'range',
                        'RANGE_LIMIT_EXCEEDED',
                        `Unique PDF range bytes (${uniqueReadBytes + deltaUnique}) exceeded limit (${openedLimits.maxUniqueRangeBytes})`,
                    ),
                );
            }
            if (pendingRange !== null) {
                return Promise.reject(
                    new PdfRasterRendererError('range', 'RANGE_CONCURRENCY_VIOLATION', 'More than one outstanding range request'),
                );
            }

            aggregateReadBytes += length;
            uniqueReadBytes += addUniqueByteInterval(uniqueIntervals, offset, offset + length);
            const requestId = nextRangeRequestId++;
            return new Promise<Uint8Array>((resolve, reject) => {
                pendingRange = {requestId, offset, length, resolve, reject};
                postToMain({
                    type: 'read',
                    job: boundJob!,
                    revision: openedRevision!,
                    requestId,
                    offset,
                    length,
                });
            });
        };

        const nextPromise = rangeQueue.then(execute);
        rangeQueue = nextPromise.then(
            () => undefined,
            () => undefined,
        );
        return nextPromise;
    }

    async function handleOpen(message: Extract<TPdfRasterMainToRendererMessage, {type: 'open'}>) {
        if (closedOrCanceled || pdfDocument !== null || activeLoadingTask !== null) {
            sendFailed('open', 'INVALID_STATE', 'Document is already opened or job is closed');
            return;
        }
        openedRevision = message.revision;
        openedLimits = message.limits;
        aggregateReadBytes = 0;
        uniqueReadBytes = 0;
        uniqueIntervals.length = 0;

        try {
            await preparePdfjsBrowserRuntime(pdfjsLib);
            if (closedOrCanceled) {
                return;
            }
            const docLength = message.length;
            const chunkSize = message.limits.maxRangeReadBytes;
            const commonOptions = createPdfjsDocumentOptions(pdfjsLib);

            let loadingTask: ReturnType<typeof pdfjsLib.getDocument>;
            if (docLength <= chunkSize) {
                const initialData = await requestBoundedRange(0, docLength, docLength);
                if (closedOrCanceled) {
                    return;
                }
                loadingTask = pdfjsLib.getDocument({
                    data: initialData,
                    disableStream: true,
                    disableAutoFetch: true,
                    ...commonOptions,
                });
            } else {
                const initialData = await requestBoundedRange(0, chunkSize, docLength);
                if (closedOrCanceled) {
                    return;
                }
                const tailStart = Math.max(chunkSize, docLength - chunkSize);
                const tailLength = docLength - tailStart;
                let preloadedTail: Uint8Array | null = await requestBoundedRange(tailStart, tailLength, docLength);
                if (closedOrCanceled) {
                    return;
                }

                class BoundedHostRangeTransport extends pdfjsLib.PDFDataRangeTransport {
                    private aborted = false;
                    private deliveryChain: Promise<void> = Promise.resolve();

                    public constructor() {
                        super(docLength, initialData, false);
                    }

                    public clearPreloadedTail() {
                        preloadedTail = null;
                    }

                    public override requestDataRange = (begin: number, end: number) => {
                        if (this.aborted || closedOrCanceled || end <= begin) {
                            return;
                        }
                        this.deliveryChain = this.deliveryChain.then(() => this.serveRange(begin, end));
                    };

                    public override abort = () => {
                        this.aborted = true;
                        preloadedTail = null;
                    };

                    private async serveRange(begin: number, end: number) {
                        if (this.aborted || closedOrCanceled) {
                            return;
                        }
                        try {
                            if (end - begin > message.limits.maxSingleRangeSpanBytes) {
                                throw new PdfRasterRendererError(
                                    'range',
                                    'RANGE_LIMIT_EXCEEDED',
                                    `Single PDF.js range span ${end - begin} exceeds limit ${message.limits.maxSingleRangeSpanBytes}`,
                                );
                            }
                            for (let pieceBegin = begin; pieceBegin < end;) {
                                if (this.aborted || closedOrCanceled) {
                                    return;
                                }
                                const pieceEnd = Math.min(end, pieceBegin + chunkSize);
                                const pieceLength = pieceEnd - pieceBegin;
                                let piece: Uint8Array;
                                if (preloadedTail !== null && pieceBegin >= tailStart && pieceEnd <= docLength) {
                                    piece = preloadedTail.slice(pieceBegin - tailStart, pieceEnd - tailStart);
                                } else {
                                    piece = await requestBoundedRange(pieceBegin, pieceLength, docLength);
                                }
                                if (piece.byteLength !== pieceLength) {
                                    throw new PdfRasterRendererError(
                                        'range',
                                        'SHORT_READ',
                                        `Short range piece: expected ${pieceLength}, got ${piece.byteLength}`,
                                    );
                                }
                                if (this.aborted || closedOrCanceled) {
                                    return;
                                }
                                this.onDataRange(begin, piece, pieceEnd === end);
                                pieceBegin = pieceEnd;
                            }
                        } catch (error) {
                            if (!this.aborted && !closedOrCanceled) {
                                this.aborted = true;
                                preloadedTail = null;
                                const typed =
                                    error instanceof PdfRasterRendererError
                                        ? error
                                        : new PdfRasterRendererError('range', 'DOCUMENT_OPEN_FAILED', getErrorMessage(error));
                                this.abort();
                                if (activePageController !== null && !activePageController.signal.aborted) {
                                    activePageController.abort(typed);
                                }
                                if (activePageSeq !== null) {
                                    activePageFailedSeq = activePageSeq;
                                }
                                sendFailed(typed.stage, typed.code, typed.message, activePageSeq ?? undefined);
                            }
                        }
                    }
                }

                const transport = new BoundedHostRangeTransport();
                activeRangeTransport = transport;
                loadingTask = pdfjsLib.getDocument({
                    range: transport,
                    rangeChunkSize: chunkSize,
                    disableStream: true,
                    disableAutoFetch: true,
                    ...commonOptions,
                });
                activeLoadingTask = loadingTask;
                const openedDoc = (await loadingTask.promise) as unknown as IPdfDocument;
                transport.clearPreloadedTail();
                if (closedOrCanceled) {
                    await loadingTask.destroy().catch(() => undefined);
                    return;
                }
                pdfDocument = openedDoc;
                postToMain({
                    type: 'opened',
                    job: message.job,
                    numPages: openedDoc.numPages,
                });
                return;
            }

            activeLoadingTask = loadingTask;
            const openedDoc = (await loadingTask.promise) as unknown as IPdfDocument;
            if (closedOrCanceled) {
                await loadingTask.destroy().catch(() => undefined);
                return;
            }
            pdfDocument = openedDoc;
            postToMain({
                type: 'opened',
                job: message.job,
                numPages: openedDoc.numPages,
            });
        } catch (error) {
            if (closedOrCanceled) {
                return;
            }
            const typed =
                error instanceof PdfRasterRendererError
                    ? error
                    : new PdfRasterRendererError('open', 'DOCUMENT_OPEN_FAILED', getErrorMessage(error));
            sendFailed(typed.stage, typed.code, typed.message);
        }
    }

    async function handleProbePage(message: Extract<TPdfRasterMainToRendererMessage, {type: 'probePage'}>) {
        if (closedOrCanceled) {
            sendFailed('probe', 'CANCELED', 'Job is closed or canceled', message.seq);
            return;
        }
        if (pdfDocument === null || openedLimits === null) {
            sendFailed('probe', 'INVALID_STATE', 'Cannot probe page before document is opened', message.seq);
            return;
        }
        if (message.seq <= lastSeenSeq) {
            sendFailed('probe', 'DUPLICATE_SEQ', `Duplicate or out-of-order page seq ${message.seq}`, message.seq);
            return;
        }
        if (activePageSeq !== null || pendingRelease !== null) {
            sendFailed('probe', 'INVALID_STATE', 'Only one page operation may be active at a time', message.seq);
            return;
        }
        if (message.page < 1 || message.page > pdfDocument.numPages) {
            sendFailed('probe', 'PAGE_OUT_OF_RANGE', `Page ${message.page} is out of range (1..${pdfDocument.numPages})`, message.seq);
            return;
        }
        const remainingMs = message.deadline - Date.now();
        if (remainingMs <= 0) {
            sendFailed('probe', 'DEADLINE_EXCEEDED', 'Probe deadline expired before start', message.seq);
            return;
        }

        lastSeenSeq = message.seq;
        activePageSeq = message.seq;
        const pageController = new AbortController();
        activePageController = pageController;
        const deadlineTimer = setTimeout(() => {
            activeRangeTransport?.abort();
            pageController.abort(new PdfRasterRendererError('probe', 'DEADLINE_EXCEEDED', 'Page geometry probe deadline exceeded'));
        }, remainingMs);

        let pdfPage: IPdfPage | null = null;
        try {
            pdfPage = await raceWithAbort(pdfDocument.getPage(message.page), pageController.signal);
            pageController.signal.throwIfAborted();

            const rawView = pdfPage.view;
            if (
                !Array.isArray(rawView) ||
                rawView.length !== 4 ||
                !rawView.every((coord) => typeof coord === 'number' && Number.isFinite(coord))
            ) {
                throw new PdfRasterRendererError('probe', 'DIMENSION_MISMATCH', `PDF page ${message.page} exposed invalid view geometry`);
            }
            const view: [number, number, number, number] = [rawView[0]!, rawView[1]!, rawView[2]!, rawView[3]!];
            const observedUserUnit =
                typeof pdfPage.userUnit === 'number' && Number.isFinite(pdfPage.userUnit) && pdfPage.userUnit > 0 ? pdfPage.userUnit : null;
            if (observedUserUnit === null) {
                throw new PdfRasterRendererError(
                    'probe',
                    'DIMENSION_MISMATCH',
                    `PDF page ${message.page} exposed invalid userUnit (${String(pdfPage.userUnit)})`,
                );
            }
            if (typeof pdfPage.rotate !== 'number' || !Number.isFinite(pdfPage.rotate)) {
                throw new PdfRasterRendererError(
                    'probe',
                    'DIMENSION_MISMATCH',
                    `PDF page ${message.page} exposed invalid rotate (${String(pdfPage.rotate)})`,
                );
            }
            const rotate = normalizePdfPageRotation(pdfPage.rotate);
            if (!closedOrCanceled) {
                postToMain({
                    type: 'pageProbed',
                    job: message.job,
                    seq: message.seq,
                    page: message.page,
                    view,
                    userUnit: observedUserUnit,
                    rotate,
                });
            }
        } catch (error) {
            if (!closedOrCanceled && activePageFailedSeq !== message.seq) {
                const reason = pageController.signal.aborted ? pageController.signal.reason : error;
                const typed =
                    reason instanceof PdfRasterRendererError
                        ? reason
                        : new PdfRasterRendererError(
                              'probe',
                              pageController.signal.aborted ? 'CANCELED' : 'RENDER_FAILED',
                              getErrorMessage(reason),
                          );
                sendFailed(typed.stage, typed.code, typed.message, message.seq);
            }
        } finally {
            clearTimeout(deadlineTimer);
            if (pdfPage !== null) {
                try {
                    pdfPage.cleanup();
                } catch {
                    // Best-effort cleanup.
                }
            }
            if (activePageController === pageController) {
                activePageController = null;
            }
            if (activePageSeq === message.seq) {
                activePageSeq = null;
            }
            if (activePageFailedSeq === message.seq) {
                activePageFailedSeq = null;
            }
        }
    }

    async function handleRender(message: Extract<TPdfRasterMainToRendererMessage, {type: 'render'}>) {
        if (closedOrCanceled) {
            sendFailed('render', 'CANCELED', 'Job is closed or canceled', message.seq);
            return;
        }
        if (pdfDocument === null || openedLimits === null) {
            sendFailed('render', 'INVALID_STATE', 'Cannot render before document is opened', message.seq);
            return;
        }
        if (message.seq <= lastSeenSeq) {
            sendFailed('render', 'DUPLICATE_SEQ', `Duplicate or out-of-order page seq ${message.seq}`, message.seq);
            return;
        }
        if (activePageSeq !== null || pendingRelease !== null) {
            sendFailed('render', 'INVALID_STATE', 'Only one page may be active at a time', message.seq);
            return;
        }
        if (message.page < 1 || message.page > pdfDocument.numPages) {
            sendFailed('render', 'PAGE_OUT_OF_RANGE', `Page ${message.page} is out of range (1..${pdfDocument.numPages})`, message.seq);
            return;
        }
        const remainingMs = message.deadline - Date.now();
        if (remainingMs <= 0) {
            sendFailed('render', 'DEADLINE_EXCEEDED', 'Render deadline expired before start', message.seq);
            return;
        }
        if (
            message.width > openedLimits.maxDimensionPx ||
            message.height > openedLimits.maxDimensionPx ||
            message.width * message.height > openedLimits.maxPixels
        ) {
            sendFailed('render', 'RASTER_TOO_LARGE', `Requested raster ${message.width}x${message.height} exceeds job limits`, message.seq);
            return;
        }

        lastSeenSeq = message.seq;
        activePageSeq = message.seq;
        const pageController = new AbortController();
        activePageController = pageController;
        const deadlineTimer = setTimeout(() => {
            activeRangeTransport?.abort();
            pageController.abort(new PdfRasterRendererError('render', 'DEADLINE_EXCEEDED', 'Page render deadline exceeded'));
        }, remainingMs);

        let pdfPage: IPdfPage | null = null;
        let sinkBegun = false;
        try {
            pdfPage = await raceWithAbort(pdfDocument.getPage(message.page), pageController.signal);
            pageController.signal.throwIfAborted();

            const layerPolicy = message.layerPolicy ?? 'intent-usage';
            let optionalContentConfigPromise: TPdfPageRenderOptions['optionalContentConfigPromise'];
            if (layerPolicy === 'pdf-default') {
                try {
                    const frozenConfig = await raceWithAbort(getJobPdfDefaultLayerConfig(message.intent), pageController.signal);
                    pageController.signal.throwIfAborted();
                    optionalContentConfigPromise = Promise.resolve(frozenConfig);
                } catch (error) {
                    if (error instanceof PdfRasterLayerPolicyUnavailableError) {
                        throw new PdfRasterRendererError('render', 'LAYER_POLICY_UNAVAILABLE', error.message);
                    }
                    throw error;
                }
            }

            const observedUserUnit =
                typeof pdfPage.userUnit === 'number' && Number.isFinite(pdfPage.userUnit) && pdfPage.userUnit > 0 ? pdfPage.userUnit : null;
            if (observedUserUnit === null || Math.abs(observedUserUnit - message.userUnit) > 1e-4) {
                throw new PdfRasterRendererError(
                    'render',
                    'DIMENSION_MISMATCH',
                    `PDF page ${message.page} userUnit (${String(pdfPage.userUnit)}) does not match approved plan userUnit (${message.userUnit})`,
                );
            }

            const boxRaster = createBrowserPdfBoxRaster(
                pdfPage,
                {
                    ...message.box,
                    rotation: message.rotation,
                    userUnit: message.userUnit,
                },
                message.dpi,
                message.region,
            );
            if (boxRaster.width !== message.width || boxRaster.height !== message.height) {
                throw new PdfRasterRendererError(
                    'render',
                    'DIMENSION_MISMATCH',
                    `Computed raster ${boxRaster.width}x${boxRaster.height} does not match approved plan ${message.width}x${message.height}`,
                );
            }

            await sendToSinkAndWait(
                {
                    type: 'begin',
                    job: message.job,
                    seq: message.seq,
                    width: message.width,
                    height: message.height,
                    channels: message.channels,
                    tileCapPx: openedLimits.maxTilePx,
                },
                'ready',
                pageController.signal,
            );
            sinkBegun = true;

            await streamBrowserPdfRasterTiles(pdfPage, boxRaster.viewport, pageController.signal, {
                annotationMode: mapAnnotationMode(message.annotations),
                intent: message.intent,
                ...(optionalContentConfigPromise === undefined ? {} : {optionalContentConfigPromise}),
                maxPixels: openedLimits.maxPixels,
                maxDimensionPx: openedLimits.maxDimensionPx,
                tileSizePx: openedLimits.maxTilePx,
                channels: message.channels,
                willReadFrequently: true,
                region: {
                    x: boxRaster.x,
                    y: boxRaster.y,
                    width: message.width,
                    height: message.height,
                },
                tooLarge: (w, h) => new PdfRasterRendererError('render', 'RASTER_TOO_LARGE', `Raster ${w}x${h} exceeds limits`),
                onTile: async (tile, _canvas, context) => {
                    pageController.signal.throwIfAborted();
                    const imageData = context.getImageData(0, 0, tile.tileWidth, tile.tileHeight);
                    const buffer = imageData.data.buffer;
                    // Transfer the tile RGBA buffer directly to the dedicated OPFS sink worker;
                    // await its ack before painting the next tile (strict 1-tile backpressure).
                    await sendToSinkAndWait(
                        {
                            type: 'tile',
                            job: message.job,
                            seq: message.seq,
                            tileIndex: tile.tileIndex,
                            left: tile.left,
                            top: tile.top,
                            tileWidth: tile.tileWidth,
                            tileHeight: tile.tileHeight,
                            rgbaBuffer: buffer,
                        },
                        'ack',
                        pageController.signal,
                        [buffer],
                    );
                },
            });

            pageController.signal.throwIfAborted();
            const completed = await sendToSinkAndWait(
                {
                    type: 'finish',
                    job: message.job,
                    seq: message.seq,
                },
                'completed',
                pageController.signal,
            );
            pageController.signal.throwIfAborted();
            if (closedOrCanceled) {
                throw new PdfRasterRendererError('render', 'CANCELED', 'Job canceled before pageReady');
            }

            const blobUrl = URL.createObjectURL(completed.file);
            pendingRelease = {
                seq: message.seq,
                blobUrl,
                file: completed.file,
                pdfPage,
            };
            pdfPage = null;
            sinkBegun = false;
            postToMain({
                type: 'pageReady',
                job: message.job,
                seq: message.seq,
                bytes: completed.bytes,
                blobUrl,
            });
        } catch (error) {
            if (sinkBegun && !closedOrCanceled) {
                await sendToSinkAndWait({type: 'release', job: message.job, seq: message.seq}, 'released').catch(() => undefined);
            }
            if (pdfPage !== null) {
                try {
                    pdfPage.cleanup();
                } catch {
                    // Best-effort cleanup.
                }
            }
            if (!closedOrCanceled && activePageFailedSeq !== message.seq) {
                const reason = pageController.signal.aborted ? pageController.signal.reason : error;
                const typed =
                    reason instanceof PdfRasterRendererError
                        ? reason
                        : new PdfRasterRendererError(
                              'render',
                              pageController.signal.aborted ? 'CANCELED' : 'RENDER_FAILED',
                              getErrorMessage(reason),
                          );
                sendFailed(typed.stage, typed.code, typed.message, message.seq);
            }
        } finally {
            clearTimeout(deadlineTimer);
            if (activePageController === pageController) {
                activePageController = null;
            }
            if (activePageSeq === message.seq) {
                activePageSeq = null;
            }
            if (activePageFailedSeq === message.seq) {
                activePageFailedSeq = null;
            }
        }
    }

    async function handlePageAck(message: Extract<TPdfRasterMainToRendererMessage, {type: 'pageAck'}>) {
        const current = pendingRelease;
        if (!current || current.seq !== message.seq) {
            sendFailed('release', 'INVALID_STATE', `Unexpected pageAck for seq ${message.seq}`, message.seq);
            return;
        }
        pendingRelease = null;
        try {
            URL.revokeObjectURL(current.blobUrl);
        } catch {
            // Best-effort revoke.
        }
        current.file = null;
        try {
            if (sinkWorker !== null) {
                await sendToSinkAndWait({type: 'release', job: message.job, seq: message.seq}, 'released');
            }
        } catch (error) {
            if (!closedOrCanceled) {
                const typed =
                    error instanceof PdfRasterRendererError
                        ? error
                        : new PdfRasterRendererError('release', 'SINK_FAILED', getErrorMessage(error));
                sendFailed(typed.stage, typed.code, typed.message, message.seq);
            }
            return;
        } finally {
            try {
                current.pdfPage.cleanup();
            } catch {
                // Best-effort page cleanup.
            }
        }
        if (!closedOrCanceled) {
            postToMain({
                type: 'pageReleased',
                job: message.job,
                seq: message.seq,
            });
        }
    }

    async function teardownJob(reason: string) {
        if (closingPromise !== null) {
            return closingPromise;
        }
        closedOrCanceled = true;
        closingPromise = (async () => {
            if (activePageController !== null) {
                activePageController.abort(new PdfRasterRendererError('close', 'CANCELED', reason));
                activePageController = null;
            }
            rejectPendingRange(new PdfRasterRendererError('range', 'CANCELED', reason));
            if (pendingRelease !== null) {
                const released = pendingRelease;
                pendingRelease = null;
                try {
                    URL.revokeObjectURL(released.blobUrl);
                } catch {
                    // Best-effort revoke.
                }
                released.file = null;
                try {
                    released.pdfPage.cleanup();
                } catch {
                    // Best-effort page cleanup.
                }
            }
            if (sinkWorker !== null && boundJob !== null) {
                const worker = sinkWorker;
                rejectPendingSink(new PdfRasterRendererError('close', 'CANCELED', reason));
                const abortController = new AbortController();
                const abortTimer = setTimeout(() => abortController.abort(), 500);
                try {
                    await sendToSinkAndWait({type: 'abort', job: boundJob}, 'aborted', abortController.signal);
                } catch {
                    // Forced worker termination follows regardless.
                } finally {
                    clearTimeout(abortTimer);
                }
                try {
                    worker.terminate();
                } catch {
                    // Best-effort worker termination.
                }
                sinkWorker = null;
            }
            if (activeRangeTransport !== null) {
                try {
                    activeRangeTransport.abort();
                } catch {
                    // Best-effort transport abort.
                }
                activeRangeTransport = null;
            }
            pdfDefaultLayerConfigCache.clear();
            if (activeLoadingTask !== null) {
                const task = activeLoadingTask;
                activeLoadingTask = null;
                pdfDocument = null;
                await Promise.race([task.destroy().catch(() => undefined), new Promise<void>((resolve) => setTimeout(resolve, 1_000))]);
            }
            if (boundJob !== null) {
                postToMain({
                    type: 'closed',
                    job: boundJob,
                });
            }
        })();
        return closingPromise;
    }

    function handleMainMessage(raw: unknown) {
        const message = parsePdfRasterMainToRendererMessage(raw);
        if (!message) {
            sendFailed('handshake', 'INVALID_MESSAGE', 'Renderer received an invalid protocol frame from main');
            return;
        }
        if (boundJob !== null && message.job !== boundJob) {
            sendFailed('handshake', 'STALE_JOB', `Message job ${message.job} does not match bound job ${boundJob}`);
            return;
        }
        switch (message.type) {
            case 'open':
                void handleOpen(message);
                break;
            case 'range': {
                const waiting = pendingRange;
                if (!waiting || waiting.requestId !== message.requestId) {
                    return;
                }
                pendingRange = null;
                if (message.offset !== waiting.offset || message.bytes.byteLength !== waiting.length) {
                    waiting.reject(
                        new PdfRasterRendererError(
                            'range',
                            'SHORT_READ',
                            `Range reply mismatch: expected ${waiting.length} bytes at ${waiting.offset}, got ${message.bytes.byteLength} at ${message.offset}`,
                        ),
                    );
                    return;
                }
                waiting.resolve(message.bytes);
                break;
            }
            case 'rangeError': {
                const waiting = pendingRange;
                if (!waiting || waiting.requestId !== message.requestId) {
                    return;
                }
                pendingRange = null;
                waiting.reject(new PdfRasterRendererError('range', message.code, message.reason));
                break;
            }
            case 'probePage':
                void handleProbePage(message);
                break;
            case 'render':
                void handleRender(message);
                break;
            case 'pageAck':
                void handlePageAck(message);
                break;
            case 'cancel':
                void teardownJob(message.reason ?? 'Canceled by host');
                break;
            case 'close':
                void teardownJob('Closed by host');
                break;
        }
    }

    window.addEventListener('message', (event: MessageEvent) => {
        if (event.source !== window || event.origin !== window.location.origin) {
            return;
        }
        if (boundPort !== null) {
            return;
        }
        const handshake = parsePdfRasterPortHandshake(event.data);
        if (!handshake || event.ports.length !== 1) {
            return;
        }
        const [port] = event.ports;
        if (!port) {
            return;
        }
        boundPort = port;
        boundJob = handshake.job;
        port.addEventListener('message', (portEvent: MessageEvent) => {
            handleMainMessage(portEvent.data);
        });
        port.start();
        postToMain({
            type: 'ready',
            job: handshake.job,
            nonce: handshake.nonce,
            engineIdentity: `pdfjs-${pdfjsLib.version}`,
        });
    });

    window.postMessage({type: PDF_RASTER_READY_MESSAGE_TYPE}, window.location.origin);
}

if (typeof window !== 'undefined') {
    startPdfRasterRenderer();
}
