import { BrowserWasmIdentityError, type TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { getErrorMessage } from '@app/utils/error';
import { createNativeWasmToolLoader, type TNativeWasmCallResult } from '@app/platform/browser/nativeWasmTool';
import { NativeWasmThreadStartError } from '@app/platform/browser/nativeWasmThreadedTool';
import {
    readScanCleanupEngineWorkerThreads,
    SCAN_CLEANUP_ENGINE_MAXIMUM_MEMORY_PAGES,
} from '@app/platform/browser-api/scanCleanupEngineWorkerName';
import type { INativeErrorEnvelope } from '@contracts/nativeErrors';
import type { IOcrOrientationPrediction, IOcrPageLayoutAnalysis, IOcrTableGridAnalysis, IOcrTableWordBox } from '@contracts/ocrPageLayout';
import type { TScanCleanupWasmOutcome } from '@contracts/scan-cleanup/browserScanCleanupWorker';
import { BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH, BROWSER_SCAN_CLEANUP_WASM_PATH } from '@app/platform/browser/browserToolWasmPaths';
import {
    decodeScanCleanupWasmAnalyzeOcrLayoutResult,
    decodeScanCleanupWasmAnalyzeResult,
    decodeScanCleanupWasmAnalyzeTableGridResult,
    decodeScanCleanupWasmDetectOrientationResult,
    decodeScanCleanupWasmPlanAnalysisResult,
    decodeScanCleanupWasmReduceInkPriorResult,
    decodeScanCleanupWasmRenderPageResult,
    decodeScanCleanupWasmRenderPreviewResult,
    decodeScanCleanupWasmSampleInkResult,
    decodeScanCleanupWasmSubPageStage,
    measureScanCleanupWasmRequestFrameBytes,
    prepareScanCleanupWasmAnalyzeOcrLayoutRequest,
    prepareScanCleanupWasmAnalyzeRequest,
    prepareScanCleanupWasmAnalyzeTableGridRequest,
    prepareScanCleanupWasmDetectOrientationRequest,
    prepareScanCleanupWasmPlanAnalysisRequest,
    prepareScanCleanupWasmReduceInkPriorRequest,
    prepareScanCleanupWasmRenderPageRequest,
    prepareScanCleanupWasmRenderPreviewRequest,
    prepareScanCleanupWasmSampleInkRequest,
    writeScanCleanupWasmRequestFrameInto,
    type IScanCleanupWasmAnalyzeRequest,
    type IScanCleanupWasmAnalyzeResult,
    type IScanCleanupWasmPlane,
    type IScanCleanupWasmPreparedRequestFrame,
    type IScanCleanupWasmRenderPageRequest,
    type IScanCleanupWasmRenderPageResult,
    type IScanCleanupWasmRenderPreviewRequest,
    type IScanCleanupWasmRenderPreviewResult,
    type IScanCleanupWasmReduceInkPriorResult,
    type IScanCleanupWasmSampleInkRequest,
    type IScanCleanupWasmSampleInkResult,
    type IScanCleanupWasmSubPageProgress,
    type TScanCleanupEncodedRaster,
    type TScanCleanupWasmPlanAnalysisRequest,
    type TScanCleanupWasmPlanAnalysisResult,
    type TScanCleanupWasmPreviewEncoding,
    type TScanCleanupWasmReduceInkPriorRequest,
} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import {
    SCAN_CLEANUP_WASM_MAX_OUTPUT_BYTES,
    SCAN_CLEANUP_WASM_MAX_REQUEST_BYTES,
} from '@contracts/scan-cleanup/browserScanCleanupWasm.generated';
import {
    createOcrScanCleanupOptions,
    readOcrScanCleanupGeometry,
    type IOcrScanCleanupGeometry,
    type TOcrScanCleanupMode,
} from '@contracts/scan-cleanup/ocrPreprocessing';

/**
 * The browser scan-cleanup engine for this thread. It is synchronous WASM, so
 * call it from a worker: the OCR preprocessing worker or a dedicated cleanup
 * worker. A request cannot be cancelled once it runs; terminate the worker
 * instead. The worker's name, read once here, says whether it runs the
 * threaded build and on how many threads.
 */
const workerName: unknown = Reflect.get(globalThis, 'name');
const engineThreads = readScanCleanupEngineWorkerThreads(typeof workerName === 'string' ? workerName : undefined);
let activeProgressListener: ((progress: IScanCleanupWasmSubPageProgress) => void) | null = null;
const handleWasmProgress = (stageCode: number, completed: number, total: number) => {
    const listener = activeProgressListener;
    if (listener === null) {
        return;
    }
    const stage = decodeScanCleanupWasmSubPageStage(stageCode >>> 0);
    if (stage === null) {
        return;
    }
    listener({
        stage,
        completed: completed >>> 0,
        total: total >>> 0,
    });
};
const engine = createNativeWasmToolLoader({
    path: BROWSER_SCAN_CLEANUP_WASM_PATH,
    prefix: 'evb_scan_cleanup',
    runExport: 'run',
    label: 'browser cleanup engine',
    maxRequestBytes: SCAN_CLEANUP_WASM_MAX_REQUEST_BYTES,
    maxOutputBytes: SCAN_CLEANUP_WASM_MAX_OUTPUT_BYTES,
    // Rust's clock traps on wasm32-unknown-unknown; stage timings read this one.
    imports: () => ({
        env: {
            evb_now_ms: () => performance.now(),
            evb_progress: handleWasmProgress,
        },
    }),
    ...(engineThreads === null
        ? {}
        : {
              threads: {
                  path: BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH,
                  count: engineThreads,
                  maximumMemoryPages: SCAN_CLEANUP_ENGINE_MAXIMUM_MEMORY_PAGES,
                  onProgress: handleWasmProgress,
              },
          }),
});

export type TBrowserScanCleanupOutcome<TResult> = TScanCleanupWasmOutcome<TResult>;

function failed(code: INativeErrorEnvelope['code'], message: string) {
    return {
        status: 'failed' as const,
        error: {
            code,
            message,
        },
    };
}

async function run<TResult>(
    prepare: () => IScanCleanupWasmPreparedRequestFrame,
    decode: (output: Uint8Array) => TResult,
    onProgress?: (progress: IScanCleanupWasmSubPageProgress) => void,
    observeIdentity?: TObserveWasmIdentity,
): Promise<TBrowserScanCleanupOutcome<TResult>> {
    let called: TNativeWasmCallResult;
    const previousListener = activeProgressListener;
    activeProgressListener = onProgress ?? null;
    try {
        const prepared = prepare();
        const byteLength = measureScanCleanupWasmRequestFrameBytes(prepared);
        called = await engine.invokeWithWriter(
            byteLength,
            (target) => writeScanCleanupWasmRequestFrameInto(prepared, target),
            undefined,
            undefined,
            observeIdentity,
        );
    } catch (error) {
        // The worker hands the request back so the page can run it on today's engine.
        if (error instanceof NativeWasmThreadStartError || error instanceof BrowserWasmIdentityError) {
            throw error;
        }
        return failed('invalid-request', getErrorMessage(error));
    } finally {
        activeProgressListener = previousListener;
    }
    if (called.status === 'failed') {
        return called;
    }
    try {
        return {
            status: 'succeeded',
            result: decode(called.output),
        };
    } catch (error) {
        return failed('invalid-request', getErrorMessage(error));
    }
}

/** Renders one page the way the desktop preview does: each output's composite. */
export function renderBrowserScanCleanupPreview(
    request: IScanCleanupWasmRenderPreviewRequest,
    onProgress?: (progress: IScanCleanupWasmSubPageProgress) => void,
    observeIdentity?: TObserveWasmIdentity,
) {
    return run(
        () => prepareScanCleanupWasmRenderPreviewRequest(request),
        decodeScanCleanupWasmRenderPreviewResult,
        onProgress,
        observeIdentity,
    ) satisfies Promise<TBrowserScanCleanupOutcome<IScanCleanupWasmRenderPreviewResult>>;
}

/**
 * Renders one page the way a one-page desktop render manifest does, preview
 * or final: matched canvas, separable layers, bilevel, picture and tone planes
 * for the destinations `page.outputs` lists, and the metadata the manifest run
 * leaves beside them.
 */
export function renderBrowserScanCleanupPage(
    request: IScanCleanupWasmRenderPageRequest,
    onProgress?: (progress: IScanCleanupWasmSubPageProgress) => void,
    observeIdentity?: TObserveWasmIdentity,
) {
    return run(
        () => prepareScanCleanupWasmRenderPageRequest(request),
        decodeScanCleanupWasmRenderPageResult,
        onProgress,
        observeIdentity,
    ) satisfies Promise<TBrowserScanCleanupOutcome<IScanCleanupWasmRenderPageResult>>;
}

/** Runs one page analysis an analysis plan asked for. */
export function analyzeBrowserScanCleanupPage(
    request: IScanCleanupWasmAnalyzeRequest,
    onProgress?: (progress: IScanCleanupWasmSubPageProgress) => void,
    observeIdentity?: TObserveWasmIdentity,
) {
    return run(
        () => prepareScanCleanupWasmAnalyzeRequest(request),
        decodeScanCleanupWasmAnalyzeResult,
        onProgress,
        observeIdentity,
    ) satisfies Promise<TBrowserScanCleanupOutcome<IScanCleanupWasmAnalyzeResult>>;
}

/**
 * Plans an analyze manifest's document sequence from the analyses so far, as
 * the desktop CLI does between its pages: the next analyses, or every page's
 * finished metadata.
 */
export function planBrowserScanCleanupAnalysis(request: TScanCleanupWasmPlanAnalysisRequest, observeIdentity?: TObserveWasmIdentity) {
    return run(
        () => prepareScanCleanupWasmPlanAnalysisRequest(request),
        decodeScanCleanupWasmPlanAnalysisResult,
        undefined,
        observeIdentity,
    ) satisfies Promise<TBrowserScanCleanupOutcome<TScanCleanupWasmPlanAnalysisResult>>;
}

/**
 * Samples one producer MRC page for document-wide ink calibration from its
 * trusted selection and background, as desktop's `sample-ink` engine call does.
 */
export function sampleBrowserScanCleanupInk(request: IScanCleanupWasmSampleInkRequest, observeIdentity?: TObserveWasmIdentity) {
    return run(
        () => prepareScanCleanupWasmSampleInkRequest(request),
        decodeScanCleanupWasmSampleInkResult,
        undefined,
        observeIdentity,
    ) satisfies Promise<TBrowserScanCleanupOutcome<IScanCleanupWasmSampleInkResult>>;
}

/** Reduces page ink samples into the document's ink prior, as desktop's `reduce-ink-prior` engine call does. */
export function reduceBrowserScanCleanupInkPrior(request: TScanCleanupWasmReduceInkPriorRequest, observeIdentity?: TObserveWasmIdentity) {
    return run(
        () => prepareScanCleanupWasmReduceInkPriorRequest(request),
        decodeScanCleanupWasmReduceInkPriorResult,
        undefined,
        observeIdentity,
    ) satisfies Promise<TBrowserScanCleanupOutcome<IScanCleanupWasmReduceInkPriorResult>>;
}

/** Runs `PageLayoutNet` semantic layout analysis on one OCR page raster (engine op 6). */
export function analyzeBrowserOcrPageLayout(input: TScanCleanupEncodedRaster, sourcePageIndex = 0, observeIdentity?: TObserveWasmIdentity) {
    return run(
        () => prepareScanCleanupWasmAnalyzeOcrLayoutRequest({ input, sourcePageIndex }),
        decodeScanCleanupWasmAnalyzeOcrLayoutResult,
        undefined,
        observeIdentity,
    ) satisfies Promise<TBrowserScanCleanupOutcome<IOcrPageLayoutAnalysis>>;
}

/** Runs `TableGridNet` split-and-merge analysis on one table region of an OCR page raster (engine op 7). */
export function analyzeBrowserOcrTableGrid(
    input: TScanCleanupEncodedRaster,
    tableBbox: readonly [number, number, number, number],
    words: readonly IOcrTableWordBox[] = [],
    sourcePageIndex = 0,
    observeIdentity?: TObserveWasmIdentity,
) {
    return run(
        () => prepareScanCleanupWasmAnalyzeTableGridRequest({ input, tableBbox, words, sourcePageIndex }),
        decodeScanCleanupWasmAnalyzeTableGridResult,
        undefined,
        observeIdentity,
    ) satisfies Promise<TBrowserScanCleanupOutcome<IOcrTableGridAnalysis>>;
}

/** Runs `OrientationNet` 4-way orientation detection on one OCR page raster (engine op 8). */
export function detectBrowserOcrOrientation(input: TScanCleanupEncodedRaster, sourcePageIndex = 0, observeIdentity?: TObserveWasmIdentity) {
    return run(
        () => prepareScanCleanupWasmDetectOrientationRequest({ input, sourcePageIndex }),
        decodeScanCleanupWasmDetectOrientationResult,
        undefined,
        observeIdentity,
    ) satisfies Promise<TBrowserScanCleanupOutcome<IOcrOrientationPrediction>>;
}

export interface IBrowserOcrScanCleanupResult extends IOcrScanCleanupGeometry {
    plane: IScanCleanupWasmPlane;
    orientation?: IOcrOrientationPrediction;
}

/**
 * Preprocesses one rendered OCR page exactly as desktop OCR does: the shared
 * pinned options, page scope, one output, and an inverse transform OCR can map
 * recognized words back through. A failure, or an output of another size than
 * the input, leaves the fallback to the caller, which recognizes the raw
 * render and reports it.
 */
export async function preprocessBrowserOcrPage(
    input: TScanCleanupEncodedRaster,
    mode: TOcrScanCleanupMode,
    dpi: number,
    planeEncoding: TScanCleanupWasmPreviewEncoding = 'raw',
    detectOrientation = false,
): Promise<TBrowserScanCleanupOutcome<IBrowserOcrScanCleanupResult>> {
    const rendered = await renderBrowserScanCleanupPreview({
        input,
        page: {
            options: createOcrScanCleanupOptions(mode, dpi),
            sourcePageIndex: 0,
            canvasScope: 'page',
            ...(detectOrientation ? { detectOrientation: true } : {}),
        },
        planeEncoding,
    });
    if (rendered.status === 'failed') {
        return rendered;
    }
    const [output, ...extra] = rendered.result.outputs;
    if (!output || extra.length > 0) {
        return failed('invalid-request', 'OCR preprocessing produced no single page');
    }
    try {
        return {
            status: 'succeeded',
            result: {
                plane: output.plane,
                ...readOcrScanCleanupGeometry(output.metadata),
                ...(detectOrientation && rendered.result.orientation !== undefined ? { orientation: rendered.result.orientation } : {}),
            },
        };
    } catch (error) {
        return failed('invalid-request', `OCR preprocessing metadata is unusable: ${getErrorMessage(error)}`);
    }
}
