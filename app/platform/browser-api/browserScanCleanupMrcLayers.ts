import type { IScanCleanupWasmTrustedMrcLayers } from '@contracts/scan-cleanup/browserScanCleanupWasm';
import {
    isBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWorkerRequestMap,
    type IBrowserPageOpsWorkerResultMap,
} from '@contracts/browserPageOpsWorker';
import {
    SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
    SCAN_CLEANUP_PREVIEW_MAX_MRC_MEMORY_BYTES,
    SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
} from '@contracts/scan-cleanup/previewPageInput';
import {
    buildPdfMrcLayerRequests,
    decodeInspectedScanCleanupDocument,
    isAdmittedStraightI2Selection,
    selectPdfMrcRows,
    toI1MrcRows,
    type IPdfMrcLayerRequest,
    type TAdmittedPdfMrcRowSelection,
    type TPdfMrcMaskDecode,
} from '@evb/scan-cleanup/core/pdfMrcLayerSelection';
import { resolveSourceMrcLayerRejection } from '@evb/scan-cleanup/core/policy/scanCleanupRepresentationPolicy';
import type { IPdfPageSize } from '@evb/scan-cleanup/core/types';
import type { TBrowserHeavyWorkerPriority } from '@app/platform/browser-api/browserWorkerAdmission';
import { runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import type { IBrowserScanCleanupSource } from '@app/platform/browser-api/browserScanCleanupJob';

/*
 * A compact MRC page's own layers, read from the revision's Blob by the
 * page-ops engine, as desktop's `extractPdfMrcLayers` (I3 preview tuple) and
 * `extractPdfMrcLayersBatch` (I2 batch) read them from its file. Any layer the
 * engine declines, `/JBIG2Globals` among the reasons, leaves the page to whole
 * page reconstruction, with its source intact.
 */

/** A page's source MRC layers in memory, as the cleanup engine and the image combiner take them. */
export interface IBrowserSourceMrcLayers {
    backgroundDpi: number;
    foregroundDpi: number;
    foregroundWidth: number;
    foregroundHeight: number;
    selectionMaskDecode: TPdfMrcMaskDecode;
    /** The cleanup engine's trusted selection and background attachments. */
    trustedMrc: IScanCleanupWasmTrustedMrcLayers;
    /** The source foreground JP2, which a page that reuses its layers embeds byte for byte. */
    foreground: Uint8Array;
}

/** What one batch page's I2 extraction reads: its three layer descriptors, selection mask first. */
export interface IBrowserMrcLayerPlan {
    pageNumber: number;
    requests: readonly [IPdfMrcLayerRequest, IPdfMrcLayerRequest, IPdfMrcLayerRequest];
    selection: TAdmittedPdfMrcRowSelection;
}

interface IMrcLayerReadOptions {
    signal: AbortSignal;
    admissionPriority?: TBrowserHeavyWorkerPriority;
    onEngineIdentity?: ((sha256: string) => void) | undefined;
}

const isStaleBlobError = (error: unknown) =>
    error instanceof Error &&
    (error.name === 'NotReadableError' || Reflect.get(error, 'code') === 'NotReadableError' || error.message.includes('NotReadableError'));

/** Runs one page-ops request on the source's Blob, refreshing a stale OPFS File handle once. */
async function runOnSource<K extends 'inspectScanCleanupPdf' | 'extractMrcLayer' | 'extractMrcDecoded'>(
    source: IBrowserScanCleanupSource,
    type: K,
    payload: (blob: Blob) => IBrowserPageOpsWorkerRequestMap[K],
    options: IMrcLayerReadOptions,
): Promise<IBrowserPageOpsWorkerResultMap[K]> {
    const run = (blob: Blob) =>
        runBrowserPageOpsWorkerRequest(type, payload(blob), {
            signal: options.signal,
            requireWorker: true,
            admissionPriority: options.admissionPriority ?? 'interactive',
            ...(options.onEngineIdentity === undefined ? {} : { onEngineIdentity: options.onEngineIdentity }),
        });
    try {
        return await run(source.source!);
    } catch (error) {
        if (isStaleBlobError(error) && source.refreshSource && !options.signal.aborted) {
            return run(await source.refreshSource());
        }
        throw error;
    }
}

/**
 * Whether a failed layer read declines only the page, as desktop logs an engine or worker failure and
 * reconstructs the page; a cancellation ends the run instead.
 */
function isLayerDecline(error: unknown, signal: AbortSignal) {
    signal.throwIfAborted();
    return !(error instanceof DOMException && error.name === 'AbortError');
}

/**
 * The page's I3 preview tuple (`extractMrcDecoded`, op 49): its normalized selection PNG, its raw foreground
 * JP2 and its background PNG, one layer per call in desktop's order, under the revision's page-ops session.
 * Cancellation is checked before every layer, so a superseded preview writes no further plane. Null when the
 * engine declines any layer, when the page's geometry does not prove the layers show it, or when no worker
 * can read the Blob.
 */
export async function extractBrowserPreviewMrcLayers(
    source: IBrowserScanCleanupSource,
    pageSize: IPdfPageSize,
    signal: AbortSignal,
): Promise<IBrowserSourceMrcLayers | null> {
    if (source.source === undefined) {
        return null;
    }
    const layers = new Map<
        'selectionMask' | 'foreground' | 'background',
        Extract<IBrowserPageOpsWorkerResultMap['extractMrcDecoded'], { report: unknown }>
    >();
    for (const layer of ['selectionMask', 'foreground', 'background'] as const) {
        signal.throwIfAborted();
        let result: IBrowserPageOpsWorkerResultMap['extractMrcDecoded'];
        try {
            result = await runOnSource(
                source,
                'extractMrcDecoded',
                (blob) => ({
                    source: blob,
                    ...(source.sessionId === undefined ? {} : { sessionId: source.sessionId }),
                    request: {
                        pageNumber: pageSize.pageNumber,
                        layer,
                        backgroundFormat: 'png',
                        maxPixels: SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
                        maxMemoryBytes: SCAN_CLEANUP_PREVIEW_MAX_MRC_MEMORY_BYTES,
                    },
                }),
                { signal },
            );
        } catch (error) {
            if (isLayerDecline(error, signal)) {
                return null;
            }
            throw error;
        }
        if (isBrowserPageOpsWasmFailure(result) || result.report.status !== 'extracted') {
            return null;
        }
        layers.set(layer, result);
    }
    signal.throwIfAborted();
    const mask = layers.get('selectionMask')!;
    const foreground = layers.get('foreground')!;
    const background = layers.get('background')!;
    if (mask.report.status !== 'extracted' || foreground.report.status !== 'extracted' || background.report.status !== 'extracted') {
        return null;
    }
    for (const report of [mask.report, foreground.report, background.report]) {
        if (
            report.widthPx > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
            report.heightPx > SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX ||
            report.widthPx * report.heightPx > SCAN_CLEANUP_PREVIEW_MAX_PIXELS
        ) {
            return null;
        }
    }
    const extracted: IBrowserSourceMrcLayers = {
        backgroundDpi: background.report.dpi,
        foregroundDpi: foreground.report.dpi,
        foregroundWidth: foreground.report.widthPx,
        foregroundHeight: foreground.report.heightPx,
        // I3 normalizes the selection to the default polarity, whatever the source's.
        selectionMaskDecode: 'default',
        trustedMrc: {
            selection: mask.data,
            selectionEncoding: 'raster',
            background: background.data,
        },
        foreground: foreground.data,
    };
    return resolveSourceMrcLayerRejection(pageSize, extracted) === undefined ? extracted : null;
}

const MRC_INVENTORY_WINDOW_PAGES = 64;

/**
 * Each candidate page's I2 plan from its same-revision I1 inventory (`inspectScanCleanupPdf` over the
 * revision's session), as desktop lists a batch chunk: a page with an incomplete inventory, no MRC
 * selection, or one I2 does not admit (wrapped filters, `/JBIG2Globals`, an unknown polarity) has none.
 */
export async function planBrowserMrcLayerExtraction(
    source: IBrowserScanCleanupSource,
    pageNumbers: readonly number[],
    options: IMrcLayerReadOptions,
): Promise<Map<number, IBrowserMrcLayerPlan>> {
    const plans = new Map<number, IBrowserMrcLayerPlan>();
    const sorted = [...new Set(pageNumbers)].sort((left, right) => left - right);
    for (let start = 0; start < sorted.length; start += MRC_INVENTORY_WINDOW_PAGES) {
        options.signal.throwIfAborted();
        const pages = sorted.slice(start, start + MRC_INVENTORY_WINDOW_PAGES);
        const inspected = await runOnSource(
            source,
            'inspectScanCleanupPdf',
            (blob) => ({
                source: blob,
                data: new Uint8Array(0),
                pages,
                ...(source.sessionId === undefined ? {} : { sessionId: source.sessionId }),
            }),
            options,
        );
        if (isBrowserPageOpsWasmFailure(inspected)) {
            throw new Error(`Scan cleanup could not list the compact source layers: ${inspected.error.message}`);
        }
        for (const page of decodeInspectedScanCleanupDocument(inspected).pages) {
            if (!pages.includes(page.pageNumber) || !page.rasterInventoryComplete) {
                continue;
            }
            const selection = selectPdfMrcRows(toI1MrcRows(page));
            if (selection === null || !isAdmittedStraightI2Selection(selection)) {
                continue;
            }
            plans.set(page.pageNumber, {
                pageNumber: page.pageNumber,
                requests: buildPdfMrcLayerRequests(page.pageNumber, selection),
                selection,
            });
        }
    }
    return plans;
}

/**
 * Reads one batch page's layers as desktop's I2 batch does: the three raw streams through
 * `extractMrcLayer` (op 47), selection mask first so `/JBIG2Globals` declines the page before any sibling is
 * read, then the background decoded to the P6 PPM desktop's 72-DPI wrap renders, through `extractMrcDecoded`
 * (op 49), admitted only when its samples are exact, its size the inventory's and its object the one I2
 * copied. The raw background only proves its stream; the engine reads the decoded one. Cancellation is checked
 * before every plane. Null when any step declines.
 */
export async function extractBrowserBatchMrcLayers(
    source: IBrowserScanCleanupSource,
    plan: IBrowserMrcLayerPlan,
    options: IMrcLayerReadOptions,
): Promise<IBrowserSourceMrcLayers | null> {
    if (source.source === undefined) {
        return null;
    }
    const raw: Uint8Array[] = [];
    try {
        for (const request of plan.requests) {
            options.signal.throwIfAborted();
            const result = await runOnSource(source, 'extractMrcLayer', (blob) => ({ source: blob, request }), options);
            if (
                isBrowserPageOpsWasmFailure(result) ||
                result.report.status !== 'extracted' ||
                result.data.byteLength !== request.expectedStreamLength
            ) {
                return null;
            }
            raw.push(result.data);
        }
        options.signal.throwIfAborted();
        const background = plan.selection.background;
        const decoded = await runOnSource(
            source,
            'extractMrcDecoded',
            (blob) => ({
                source: blob,
                ...(source.sessionId === undefined ? {} : { sessionId: source.sessionId }),
                request: {
                    pageNumber: plan.pageNumber,
                    layer: 'background',
                    backgroundFormat: 'ppm',
                    maxPixels: Math.max(1, background.width * background.height),
                },
            }),
            options,
        );
        if (
            isBrowserPageOpsWasmFailure(decoded) ||
            decoded.report.status !== 'extracted' ||
            decoded.report.sampleCompatibility !== 'exact' ||
            decoded.report.format !== 'ppm' ||
            decoded.report.widthPx !== background.width ||
            decoded.report.heightPx !== background.height ||
            decoded.report.objectNumber !== background.actualObjectNumber ||
            decoded.report.generationNumber !== background.actualGenerationNumber
        ) {
            return null;
        }
        options.signal.throwIfAborted();
        return {
            backgroundDpi: background.dpi,
            foregroundDpi: plan.selection.foreground.dpi,
            foregroundWidth: plan.selection.foreground.width,
            foregroundHeight: plan.selection.foreground.height,
            selectionMaskDecode: plan.selection.selection.decodePolarity,
            trustedMrc: {
                selection: raw[0]!,
                selectionEncoding: 'jbig2',
                background: decoded.data,
            },
            foreground: raw[2]!,
        };
    } catch (error) {
        if (isLayerDecline(error, options.signal)) {
            return null;
        }
        throw error;
    }
}

/** The bytes a page's layers hold while it is cleaned and combined, and the engine's decode of them. */
export function estimateBrowserMrcLayerBytes(plan: IBrowserMrcLayerPlan) {
    const { background, foreground, selection } = plan.selection;
    const backgroundPixels = background.width * background.height;
    // The decoded background is held as P6 and decoded once more in the engine; the selection is unpacked there.
    return (
        backgroundPixels * 3 * 2 +
        selection.width * selection.height +
        selection.streamLength +
        foreground.streamLength +
        background.streamLength
    );
}
