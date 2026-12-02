import type {TDocumentRef} from '@contracts/documentRef';
import {requirePageNumber} from '@contracts/pageNumbers';
import type {
    IScanCleanupDocumentPrior,
    IScanCleanupOptions,
    IScanCleanupPagePlanEvidence,
    IScanCleanupPreviewRequest,
    IScanCleanupPreviewResult,
    TScanCleanupOutputMode,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {attachScanCleanupPageOverrideDefaults, getScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';

/**
 * 96 MiB matches the IPC payload ceiling and is the bound that is meant to
 * bind: an interior page of the 392-page reference scan measures 1.03 MiB, so
 * the budget holds ~93 of them. The entry count only guards against a
 * degenerate stream of tiny payloads growing the map without limit. At eight it
 * bound first instead — the largest occupancy observed across the eight replay
 * scenarios was 8.45 MiB of 96 MiB, an effective history of two to three pages,
 * because one navigation inserts up to three entries.
 */
const SCAN_CLEANUP_PREVIEW_CACHE_MAX_ENTRIES = 128;
const SCAN_CLEANUP_PREVIEW_CACHE_MAX_BYTES = 96 * 1024 * 1024;

/**
 * A preview cache key is `<identity>\u0000<validity>`. The identity names the
 * page and the settings it was rendered from; the validity names the detection
 * evidence folded into that render, which arrives for the whole document at
 * once. Entries are stored under the identity, so a page holds one entry and a
 * validity change revalidates it on next access instead of leaving it
 * unreachable under a key nobody will ask for again.
 */
export const SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR = '\u0000';

type TScanCleanupLayoutClassification = IScanCleanupPreviewResult['pageMetadata']['layoutClassification'];

export function createScanCleanupPreviewCacheKey(
    pageNumber: number,
    previewOptions: IScanCleanupOptions,
    previewSourcePath: TDocumentRef | null,
    documentRevision: string | null = null,
    documentPrior: IScanCleanupDocumentPrior | null = null,
    // Already reduced from the shared document-canvas plan in the main
    // process. A cache key is asked for once per schedule and prefetch, so it
    // consumes the plan identity rather than re-planning the document here.
    documentCanvasSignature = '',
    // Likewise already reduced, by scanCleanupMatchedCanvasOverridesSignature.
    // This one cannot be derived here at all: `previewOptions` carries only the
    // keyed page's override, and the canvas is measured from every page's.
    matchedCanvasOverridesSignature = '',
    // Detection can settle after the first visible preview has already
    // started. It revalidates the one cached entry owned by this page.
    outputModeRecommendation: TScanCleanupOutputMode | null = null,
    softAlphaForegroundRecommendation: boolean | null = null,
    pageLayoutClassification: TScanCleanupLayoutClassification | null = null,
    pagePlanEvidence: IScanCleanupPagePlanEvidence | null = null,
    layoutDetectionComplete = false,
    // Resolved across the whole document, so this page's `ink` position can
    // move when another page's content box does.
    placementAnchors: IScanCleanupPreviewRequest['placementAnchors'] | null = null,
    detectionResultStoreId: string | null = null,
) {
    attachScanCleanupPageOverrideDefaults(previewOptions.pageOverrides, previewOptions.pageOverrideDefaults, previewOptions.marginsMm);
    const pageOverride = getScanCleanupPageOverride(previewOptions.pageOverrides, requirePageNumber(pageNumber));
    // The visible page's classification decides its own output count, while
    // the main process's canvas signature changes only when the shared
    // rectangle actually moves. Document-wide overrides remain separate
    // because they can move that rectangle before another preview is run.
    const validity = JSON.stringify({
        documentPrior,
        outputModeRecommendation,
        softAlphaForegroundRecommendation,
        canvas: previewOptions.matchPageSize ? documentCanvasSignature : '',
        canvasOverrides: previewOptions.matchPageSize ? matchedCanvasOverridesSignature : '',
        detectionResultStoreId: previewOptions.matchPageSize && previewOptions.crop ? detectionResultStoreId : null,
        pageLayoutClassification,
        pagePlanEvidence,
        layoutDetectionComplete,
        placementAnchors: previewOptions.matchPageSize ? placementAnchors : null,
    });
    const identity = JSON.stringify({
        sourcePath: previewSourcePath,
        documentRevision,
        page: pageNumber,
        documentOptions: {
            preserveOriginalQuality: previewOptions.preserveOriginalQuality === true,
            layoutMode: previewOptions.layoutMode,
            outputMode: previewOptions.outputMode,
            binarization: previewOptions.binarization ?? 'auto',
            normalizeIllumination: previewOptions.normalizeIllumination ?? true,
            thickness: previewOptions.thickness,
            crop: previewOptions.crop,
            matchPageSize: previewOptions.matchPageSize,
            pageAlignment: previewOptions.pageAlignment,
            marginsMm: previewOptions.marginsMm,
            despeckleLevel: previewOptions.despeckleLevel ?? ((previewOptions.despeckle ?? true) ? 'normal' : 'off'),
            autoDewarp: previewOptions.autoDewarp ?? false,
            autoDewarpDepth: previewOptions.autoDewarpDepth,
            readingOrder: previewOptions.readingOrder,
            skipBlankPages: previewOptions.skipBlankPages,
            pageOverrideDefaults: previewOptions.pageOverrideDefaults,
        },
        pageOverride: {
            rotationDegrees: pageOverride.rotationDegrees,
            layoutOverride: pageOverride.layoutOverride,
            excluded: pageOverride.excluded,
            manualSplit: pageOverride.manualSplit,
            manualSkewDegrees: pageOverride.manualSkewDegrees,
            manualContentBoxes: pageOverride.manualContentBoxes ?? {},
            manualZones: pageOverride.manualZones ?? {
                picture: [],
                fill: [],
            },
            placementOverrides: pageOverride.placementOverrides ?? {},
            outputModeOverride: pageOverride.outputModeOverride,
            marginsMm: pageOverride.marginsMm,
        },
    });
    return `${identity}${SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR}${validity}`;
}

export function createScanCleanupDetailTileCacheKey(
    sourceKey: string,
    viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports'],
) {
    return JSON.stringify({
        sourceKey,
        viewports: {
            ...(viewports.full === undefined ? {} : {full: viewports.full}),
            ...(viewports.left === undefined ? {} : {left: viewports.left}),
            ...(viewports.right === undefined ? {} : {right: viewports.right}),
        },
    });
}

interface ICachedPreview {
    byteLength: number;
    rawOutputIndex: number | null;
    result: Omit<IScanCleanupPreviewResult, 'rawImageData'> & {rawImageData?: Uint8Array};
    validity: string;
}

function splitCacheKey(key: string) {
    const separator = key.indexOf(SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR);
    return separator < 0
        ? {
              identity: key,
              validity: '',
          }
        : {
              identity: key.slice(0, separator),
              validity: key.slice(separator + 1),
          };
}

function sameBytes(left: Uint8Array, right: Uint8Array) {
    return left.buffer === right.buffer && left.byteOffset === right.byteOffset && left.byteLength === right.byteLength;
}

function compactPreview(result: IScanCleanupPreviewResult, validity: string): ICachedPreview {
    const rawOutputIndex = result.outputs.findIndex((output) => sameBytes(output.imageData, result.rawImageData));
    const retainedBuffers = new Set<ArrayBufferLike>();
    let byteLength = 0;
    const addBytes = (bytes: Uint8Array) => {
        if (!retainedBuffers.has(bytes.buffer)) {
            retainedBuffers.add(bytes.buffer);
            byteLength += bytes.buffer.byteLength;
        }
    };
    for (const output of result.outputs) {
        addBytes(output.imageData);
    }
    if (rawOutputIndex < 0) {
        addBytes(result.rawImageData);
    }
    const {rawImageData, ...rest} = result;
    return {
        byteLength,
        rawOutputIndex: rawOutputIndex < 0 ? null : rawOutputIndex,
        result:
            rawOutputIndex < 0
                ? {
                      ...rest,
                      rawImageData,
                  }
                : rest,
        validity,
    };
}

function materializePreview(entry: ICachedPreview): IScanCleanupPreviewResult {
    const rawImageData = entry.rawOutputIndex === null ? entry.result.rawImageData : entry.result.outputs[entry.rawOutputIndex]?.imageData;
    if (!rawImageData) {
        throw new Error('Scan cleanup preview cache entry lost its source raster');
    }
    return {
        ...entry.result,
        rawImageData,
    };
}

export interface IScanCleanupPreviewCache {
    readonly byteLength: number;
    readonly size: number;
    clear: () => void;
    delete: (key: string) => boolean;
    get: (key: string) => IScanCleanupPreviewResult | undefined;
    has: (key: string) => boolean;
    set: (key: string, result: IScanCleanupPreviewResult) => void;
}

export function createScanCleanupPreviewCache(
    options: {
        maxEntries?: number;
        maxBytes?: number;
    } = {},
): IScanCleanupPreviewCache {
    const maxEntries = options.maxEntries ?? SCAN_CLEANUP_PREVIEW_CACHE_MAX_ENTRIES;
    const maxBytes = options.maxBytes ?? SCAN_CLEANUP_PREVIEW_CACHE_MAX_BYTES;
    const entries = new Map<string, ICachedPreview>();
    let totalBytes = 0;
    const remove = (identity: string) => {
        const entry = entries.get(identity);
        if (!entry) {
            return false;
        }
        entries.delete(identity);
        totalBytes -= entry.byteLength;
        return true;
    };
    // An entry whose validity no longer matches can never be served again, so a
    // lookup that finds one drops it there and then rather than leaving its
    // bytes for LRU pressure to reclaim.
    const revalidate = (key: string, dropStale: boolean) => {
        const {identity, validity} = splitCacheKey(key);
        const entry = entries.get(identity);
        if (!entry) {
            return null;
        }
        if (entry.validity !== validity) {
            if (dropStale) {
                remove(identity);
            }
            return null;
        }
        return {
            identity,
            entry,
        };
    };
    return {
        get byteLength() {
            return totalBytes;
        },
        get size() {
            return entries.size;
        },
        clear() {
            entries.clear();
            totalBytes = 0;
        },
        delete: (key) => remove(splitCacheKey(key).identity),
        get(key) {
            const current = revalidate(key, true);
            if (!current) {
                return undefined;
            }
            entries.delete(current.identity);
            entries.set(current.identity, current.entry);
            return materializePreview(current.entry);
        },
        has: (key) => revalidate(key, false) !== null,
        set(key, result) {
            const {identity, validity} = splitCacheKey(key);
            remove(identity);
            const entry = compactPreview(result, validity);
            entries.set(identity, entry);
            totalBytes += entry.byteLength;
            while (entries.size > maxEntries || totalBytes > maxBytes) {
                const oldestIdentity = entries.keys().next().value;
                if (oldestIdentity === undefined) {
                    break;
                }
                remove(oldestIdentity);
            }
        },
    };
}
