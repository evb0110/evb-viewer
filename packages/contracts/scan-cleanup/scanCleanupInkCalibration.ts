import {
    decodeScanCleanupWasmReduceInkPriorResult,
    decodeScanCleanupWasmSampleInkResult,
    encodeScanCleanupWasmReduceInkPriorRequest,
    encodeScanCleanupWasmSampleInkRequest,
    type IScanCleanupWasmTrustedMrcLayers,
    type TScanCleanupWasmDocumentInkPrior,
    type TScanCleanupWasmDocumentInkSample,
    type TScanCleanupWasmRenderInkConsistency,
} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import type {OutputMode} from '@contracts/scan-cleanup/nativeWire.generated';

/**
 * Host-neutral document ink calibration over an injected scan-cleanup WASM
 * runner. Mirrors the three branches in `batch_cli.rs:555-633`:
 *  (a) a given prior: sample only planning pages that need one;
 *  (b) a calibration list: sample every calibration page, reduce, and reuse
 *      cached samples for planning pages keyed by `(sourcePageIndex, selection, background)`;
 *  (c) neither: sample eligible planning pages and reduce over them.
 */

export interface IScanCleanupInkEligibilityInput {
    outputMode: OutputMode;
    sourceHasBilevelLayer: boolean;
    thickness: number;
}

/** Matches `ink_sample_eligible` in `page_statistics.rs`. */
export function isScanCleanupInkSampleEligible(input: IScanCleanupInkEligibilityInput): boolean {
    return input.outputMode === 'bw' && input.sourceHasBilevelLayer && input.thickness === 0;
}

export interface IScanCleanupInkTrustedMrcSource {
    /** Stable identity for the trusted foreground selection (e.g. path or artifact key). */
    selectionKey: string;
    /** Stable identity for the trusted MRC background (e.g. path or artifact key). */
    backgroundKey: string;
    /** Loads the trusted MRC layer bytes on demand when sampling is required. */
    loadTrustedMrc: () => Promise<IScanCleanupWasmTrustedMrcLayers> | IScanCleanupWasmTrustedMrcLayers;
}

export interface IScanCleanupInkCalibrationTarget extends IScanCleanupInkTrustedMrcSource {
    sourcePageIndex: number;
    maxPixels: number;
    maxDimensionPx: number;
}

export interface IScanCleanupInkPlanningPage extends IScanCleanupInkEligibilityInput {
    sourcePageIndex: number;
    maxPixels: number;
    maxDimensionPx: number;
    /** Present only when the page supplies both trusted foreground selection and MRC background. */
    trustedMrc?: IScanCleanupInkTrustedMrcSource;
}

export interface IResolveScanCleanupInkCalibrationOptions {
    pages: readonly IScanCleanupInkPlanningPage[];
    documentInkPrior?: TScanCleanupWasmDocumentInkPrior | undefined;
    inkCalibrationPages?: readonly IScanCleanupInkCalibrationTarget[] | undefined;
    /** Executes one encoded WASM request frame (op 4 or op 5) and returns the raw result frame. */
    runEngine: (requestFrame: Uint8Array<ArrayBuffer>) => Promise<Uint8Array> | Uint8Array;
    /** Maximum concurrent sample calls (defaults to 1). */
    concurrency?: number | undefined;
    /** Optional cancellation signal checked before each engine call. */
    signal?: AbortSignal | undefined;
}

export interface IScanCleanupInkCalibrationResult {
    /**
     * Per-page `inkConsistency` payload aligned with `pages`. `undefined` when
     * the page is ineligible, yields no body-text sample, or the resolved prior
     * is unavailable (`status === 'none'`).
     */
    pageInkConsistencies: Array<TScanCleanupWasmRenderInkConsistency | undefined>;
    /**
     * Resolved document-level ink prior for manifest results and checkpoints.
     * Present in branch (a) (given prior) and branch (b) (calibration list),
     * including `{status: 'none'}` when computed and unavailable; `undefined`
     * (not computed for cross-chunk reuse) in branch (c).
     */
    resolvedDocumentInkPrior?: TScanCleanupWasmDocumentInkPrior;
}

function pageNeedsInkSample(page: IScanCleanupInkPlanningPage): page is IScanCleanupInkPlanningPage & {
    trustedMrc: IScanCleanupInkTrustedMrcSource;
} {
    return page.trustedMrc !== undefined && isScanCleanupInkSampleEligible(page);
}

function calibrationCacheKey(sourcePageIndex: number, selectionKey: string, backgroundKey: string): string {
    return JSON.stringify([sourcePageIndex, selectionKey, backgroundKey]);
}

async function mapWithConcurrency<TInput, TOutput>(
    items: readonly TInput[],
    concurrency: number,
    signal: AbortSignal | undefined,
    worker: (item: TInput, index: number, laneSignal: AbortSignal) => Promise<TOutput>,
): Promise<TOutput[]> {
    if (items.length === 0) {
        return [];
    }
    const limit = Math.max(1, Math.min(Math.floor(concurrency) || 1, items.length));
    const results = new Array<TOutput>(items.length);
    const controller = new AbortController();
    const onCallerAbort = () => {
        controller.abort(signal?.reason);
    };
    if (signal?.aborted) {
        controller.abort(signal.reason);
    } else {
        signal?.addEventListener('abort', onCallerAbort, {once: true});
    }
    let nextIndex = 0;
    let hasError = false;
    let firstError: unknown;

    const runWorker = async () => {
        while (!hasError && !controller.signal.aborted) {
            const currentIndex = nextIndex;
            if (currentIndex >= items.length) {
                return;
            }
            nextIndex += 1;
            try {
                results[currentIndex] = await worker(items[currentIndex]!, currentIndex, controller.signal);
            } catch (error) {
                if (!hasError) {
                    hasError = true;
                    firstError = error;
                    controller.abort(error);
                }
                return;
            }
        }
    };

    try {
        await Promise.allSettled(Array.from({length: limit}, () => runWorker()));
    } finally {
        signal?.removeEventListener('abort', onCallerAbort);
    }
    if (hasError) {
        throw firstError;
    }
    signal?.throwIfAborted();
    return results;
}

async function sampleCalibrationTarget(
    target: IScanCleanupInkCalibrationTarget,
    runEngine: IResolveScanCleanupInkCalibrationOptions['runEngine'],
    signal: AbortSignal | undefined,
): Promise<TScanCleanupWasmDocumentInkSample | null> {
    signal?.throwIfAborted();
    const trustedMrc = await target.loadTrustedMrc();
    signal?.throwIfAborted();
    const requestFrame = encodeScanCleanupWasmSampleInkRequest({
        page: {
            sourcePageIndex: target.sourcePageIndex,
            outputMode: 'bw',
            sourceHasBilevelLayer: true,
            thickness: 0,
            maxPixels: target.maxPixels,
            maxDimensionPx: target.maxDimensionPx,
        },
        trustedMrc,
    });
    const output = await runEngine(requestFrame);
    return decodeScanCleanupWasmSampleInkResult(output).sample;
}

async function samplePlanningPage(
    page: IScanCleanupInkPlanningPage & {trustedMrc: IScanCleanupInkTrustedMrcSource},
    runEngine: IResolveScanCleanupInkCalibrationOptions['runEngine'],
    signal: AbortSignal | undefined,
): Promise<TScanCleanupWasmDocumentInkSample | null> {
    signal?.throwIfAborted();
    const trustedMrc = await page.trustedMrc.loadTrustedMrc();
    signal?.throwIfAborted();
    const requestFrame = encodeScanCleanupWasmSampleInkRequest({
        page: {
            sourcePageIndex: page.sourcePageIndex,
            outputMode: page.outputMode,
            sourceHasBilevelLayer: page.sourceHasBilevelLayer,
            thickness: page.thickness,
            maxPixels: page.maxPixels,
            maxDimensionPx: page.maxDimensionPx,
        },
        trustedMrc,
    });
    const output = await runEngine(requestFrame);
    return decodeScanCleanupWasmSampleInkResult(output).sample;
}

async function reduceInkPrior(
    samples: Array<TScanCleanupWasmDocumentInkSample | null>,
    runEngine: IResolveScanCleanupInkCalibrationOptions['runEngine'],
    signal: AbortSignal | undefined,
): Promise<TScanCleanupWasmDocumentInkPrior> {
    signal?.throwIfAborted();
    const requestFrame = encodeScanCleanupWasmReduceInkPriorRequest({samples});
    const output = await runEngine(requestFrame);
    return decodeScanCleanupWasmReduceInkPriorResult(output).documentInkPrior;
}

function buildPageInkConsistencies(
    samples: ReadonlyArray<TScanCleanupWasmDocumentInkSample | null>,
    documentInkPrior: TScanCleanupWasmDocumentInkPrior,
): Array<TScanCleanupWasmRenderInkConsistency | undefined> {
    if (documentInkPrior.status !== 'calibrated') {
        return samples.map(() => undefined);
    }
    return samples.map((sample) =>
        sample === null
            ? undefined
            : {
                  documentInkPrior,
                  sourceSample: sample,
              },
    );
}

export async function resolveScanCleanupInkCalibration(
    options: IResolveScanCleanupInkCalibrationOptions,
): Promise<IScanCleanupInkCalibrationResult> {
    const {pages, documentInkPrior, inkCalibrationPages, runEngine, concurrency = 1, signal} = options;
    signal?.throwIfAborted();

    const anyPlanningPageNeedsSample = pages.some(pageNeedsInkSample);

    // Branch (a): a given prior from an earlier chunk or checkpoint.
    if (documentInkPrior !== undefined) {
        if (documentInkPrior.status !== 'calibrated' || !anyPlanningPageNeedsSample) {
            return {
                pageInkConsistencies: pages.map(() => undefined),
                resolvedDocumentInkPrior: documentInkPrior,
            };
        }
        const samples = await mapWithConcurrency(pages, concurrency, signal, async (page, _index, laneSignal) => {
            if (!pageNeedsInkSample(page)) {
                return null;
            }
            return samplePlanningPage(page, runEngine, laneSignal);
        });
        return {
            pageInkConsistencies: buildPageInkConsistencies(samples, documentInkPrior),
            resolvedDocumentInkPrior: documentInkPrior,
        };
    }

    // Branch (b): a calibration page list covering the batch.
    if (inkCalibrationPages !== undefined) {
        const calSamples = await mapWithConcurrency(inkCalibrationPages, concurrency, signal, (target, _index, laneSignal) =>
            sampleCalibrationTarget(target, runEngine, laneSignal),
        );
        const reducedPrior = await reduceInkPrior(calSamples, runEngine, signal);
        if (reducedPrior.status !== 'calibrated' || !anyPlanningPageNeedsSample) {
            return {
                pageInkConsistencies: pages.map(() => undefined),
                resolvedDocumentInkPrior: reducedPrior,
            };
        }
        const cachedSamples = new Map<string, TScanCleanupWasmDocumentInkSample | null>();
        for (let index = 0; index < inkCalibrationPages.length; index += 1) {
            const target = inkCalibrationPages[index]!;
            cachedSamples.set(
                calibrationCacheKey(target.sourcePageIndex, target.selectionKey, target.backgroundKey),
                calSamples[index] ?? null,
            );
        }
        const samples = await mapWithConcurrency(pages, concurrency, signal, async (page, _index, laneSignal) => {
            if (!pageNeedsInkSample(page)) {
                return null;
            }
            const key = calibrationCacheKey(page.sourcePageIndex, page.trustedMrc.selectionKey, page.trustedMrc.backgroundKey);
            if (cachedSamples.has(key)) {
                return cachedSamples.get(key) ?? null;
            }
            return samplePlanningPage(page, runEngine, laneSignal);
        });
        return {
            pageInkConsistencies: buildPageInkConsistencies(samples, reducedPrior),
            resolvedDocumentInkPrior: reducedPrior,
        };
    }

    // Branch (c): neither given prior nor calibration list; derive from planning pages.
    if (!anyPlanningPageNeedsSample) {
        return {
            pageInkConsistencies: pages.map(() => undefined),
        };
    }
    const samples = await mapWithConcurrency(pages, concurrency, signal, async (page, _index, laneSignal) => {
        if (!pageNeedsInkSample(page)) {
            return null;
        }
        return samplePlanningPage(page, runEngine, laneSignal);
    });
    const reducedPrior = await reduceInkPrior(samples, runEngine, signal);
    return {
        pageInkConsistencies: buildPageInkConsistencies(samples, reducedPrior),
    };
}
