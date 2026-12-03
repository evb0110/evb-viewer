import {isStaleRevisionError} from '@contracts/documentMutationErrors';
import type {IDocumentTextPageLayout} from '@contracts/documentTextCatalog';
import {createAbortError, isAbortError} from '@contracts/isAbortError';
import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import type {IPdfOcrPageTextVisibility} from '@contracts/pdfOcrTextVisibility';
import type {IOcrWord} from '@contracts/shared';
import {createSearchablePageTextSerializer, hasRightToLeftSearchText, normalizeExtractedPageText} from '@pdf-core/pdfSearchAlgorithms';
import {
    canAttachOperatorWordsToCanonicalText,
    extractPdfjsWordBoxesFromOperatorList,
    getPdfjsPageViewBox,
    type IPdfjsOperatorListLike,
    type IPdfjsPageViewBox,
    type TPdfjsTextOps,
} from '@pdf-core/pdfjsTextGeometry';
import {
    createPositionedPdfjsGlyphMerger,
    pdfjsTextItemIntersectsBox,
    restorePdfjsRtlItemTexts,
    type IPdfjsTextItem,
} from '@pdf-core/pdfjsTextItems';
import {
    activeMarkedContentIds,
    applyMarkedContentMarker,
    collectBandItemsInColumnOrder,
    collectBandItemsInRowOrder,
    collectStructTreeTableMcids,
    compactCatalogColumnBand,
    createCatalogReadingOrderController,
    createTaggedTableBandCoverageTracker,
    type IAdmittedCatalogColumnBand,
    type ICompactCatalogBand,
} from '@pdf-core/pdfjsReadingOrder';

export type TPdfjsPageTextPurpose = 'ocr-probe' | 'catalog' | 'visible-search';

export type TPdfjsPageCropStatus = 'uncropped' | 'cropped' | 'unknown';

export interface IPdfjsRectBox {
    readonly x: number;
    readonly y: number;
    readonly width: number;
    readonly height: number;
}

/**
 * Classifies whether a page's effective CropBox (`CropBox ∩ MediaBox`)
 * exactly equals its MediaBox. Returns `'uncropped'` only when no CropBox is
 * set or when the effective intersection exactly equals the MediaBox
 * (including a fully enclosing CropBox). Disjoint or degenerate CropBoxes
 * classify as `'cropped'`, and missing or invalid geometry returns `'unknown'`
 * so visible search never substitutes unpositioned EVB OCR lines without proof
 * that the page is uncropped.
 */
export function resolvePdfjsPageCropStatus(
    mediaBox: IPdfjsRectBox | null | undefined,
    cropBox: IPdfjsRectBox | null | undefined,
): TPdfjsPageCropStatus {
    if (
        !mediaBox ||
        !Number.isFinite(mediaBox.x) ||
        !Number.isFinite(mediaBox.y) ||
        !Number.isFinite(mediaBox.width) ||
        !Number.isFinite(mediaBox.height) ||
        mediaBox.width <= 0 ||
        mediaBox.height <= 0
    ) {
        return 'unknown';
    }
    if (cropBox === null || cropBox === undefined) {
        return 'uncropped';
    }
    if (!Number.isFinite(cropBox.x) || !Number.isFinite(cropBox.y) || !Number.isFinite(cropBox.width) || !Number.isFinite(cropBox.height)) {
        return 'unknown';
    }
    const mx0 = mediaBox.x;
    const my0 = mediaBox.y;
    const mx1 = mediaBox.x + mediaBox.width;
    const my1 = mediaBox.y + mediaBox.height;
    const cx0 = Math.max(mx0, cropBox.x);
    const cy0 = Math.max(my0, cropBox.y);
    const cx1 = Math.min(mx1, cropBox.x + cropBox.width);
    const cy1 = Math.min(my1, cropBox.y + cropBox.height);
    if (cx1 <= cx0 || cy1 <= cy0) {
        return 'cropped';
    }
    const isExactMatch = cx0 === mx0 && cy0 === my0 && cx1 === mx1 && cy1 === my1;
    return isExactMatch ? 'uncropped' : 'cropped';
}

export type TPdfjsPageTextUnavailableReason = 'extraction-failed' | 'unsupported-actual-text' | 'output-budget-exceeded';

export interface IPdfjsPageTextEvbLayer {
    readonly text: string;
    readonly layout?: IDocumentTextPageLayout;
}

export interface IPdfjsRawTextItem {
    readonly str: string;
    readonly dir?: string | undefined;
    readonly transform?: readonly number[] | undefined;
    readonly width?: number | undefined;
    readonly height?: number | undefined;
    readonly fontName?: string | undefined;
    readonly hasEOL?: boolean | undefined;
    readonly actualText?: boolean | undefined;
}

export interface IPdfjsRawMarkedContentItem {
    readonly type: string;
    readonly id?: string | undefined;
}

export interface IPdfjsRawTextStyle {
    readonly fontFamily?: string | undefined;
    readonly ascent?: number | undefined;
    readonly descent?: number | undefined;
    readonly vertical?: boolean | undefined;
}

export interface IPdfjsRawTextContent {
    readonly items: ReadonlyArray<IPdfjsRawTextItem | IPdfjsRawMarkedContentItem>;
    readonly styles?: Readonly<Record<string, IPdfjsRawTextStyle>> | undefined;
    readonly lang?: string | null | undefined;
    readonly hasUnsupportedActualText?: boolean | undefined;
}

export interface IPdfjsPageTextOptions {
    includeMarkedContent?: boolean | undefined;
    disableNormalization?: boolean | undefined;
    textBox?: 'view' | 'media' | undefined;
    applyActualText?: boolean | undefined;
    includeAnnotationText?: boolean | undefined;
}

export interface IPdfjsPageTextSource {
    getTextContent(options?: IPdfjsPageTextOptions): Promise<IPdfjsRawTextContent>;
    streamTextContent?(options?: IPdfjsPageTextOptions): ReadableStream<IPdfjsRawTextContent>;
    getOperatorList?(options?: {annotationMode?: number}): Promise<IPdfjsOperatorListLike>;
    getStructTree?(): Promise<unknown>;
    readonly view?: unknown;
}

export interface IReadPdfjsPageTextOptions {
    purpose: TPdfjsPageTextPurpose;
    ops?: TPdfjsTextOps;
    visibility?: IPdfOcrPageTextVisibility;
    /** Pre-decoded EVB OCR layer from `packages/ocr-core/readOcrLayerLayout.ts`, supplied by the caller. */
    evbLayer?: IPdfjsPageTextEvbLayer;
    cropStatus?: TPdfjsPageCropStatus;
    /** Optional UTF-8 byte ceiling enforced incrementally while streaming chunks. */
    maxOutputBytes?: number | undefined;
    signal?: AbortSignal;
    yieldControl?: () => Promise<void> | void;
}

export type TPdfjsPageTextResult =
    | {
          readonly status: 'available';
          readonly text: string;
          readonly words?: IOcrWord[];
          readonly pageWidth?: number;
          readonly pageHeight?: number;
          readonly croppedText?: true;
          readonly layout?: IDocumentTextPageLayout;
      }
    | {
          readonly status: 'unavailable';
          readonly reason: TPdfjsPageTextUnavailableReason;
          readonly message: string;
      };

const ITEM_YIELD_BATCH_SIZE = 128;
// Flush every 256 items while keeping one left halo item and one pending right
// neighbor so RTL mark/space repair matches whole-page array evaluation.
const BOUNDED_ITEM_FLUSH_BATCH_SIZE = 256;
const BOUNDED_ITEM_FLUSH_THRESHOLD = BOUNDED_ITEM_FLUSH_BATCH_SIZE + 2;

function throwIfAborted(signal: AbortSignal | undefined) {
    if (signal?.aborted) {
        throw signal.reason instanceof Error ? signal.reason : createAbortError();
    }
}

function isTextItem(item: IPdfjsRawTextItem | IPdfjsRawMarkedContentItem): item is IPdfjsRawTextItem {
    return 'str' in item;
}

function getErrorMessage(error: unknown) {
    if (error instanceof Error && error.message.length > 0) {
        return error.message;
    }
    return String(error);
}

function isPropagatedFailure(error: unknown, signal: AbortSignal | undefined) {
    return (
        signal?.aborted === true ||
        isAbortError(error) ||
        isStaleRevisionError(error) ||
        getUnprovenNativeTerminationDetail(error) !== undefined
    );
}

function toPdfjsTextItem(item: IPdfjsRawTextItem): IPdfjsTextItem {
    return {
        text: item.str,
        dir: item.dir ?? 'ltr',
        separatorAfter: item.hasEOL ? 'line' : 'none',
        ...(item.transform === undefined ? {} : {transform: item.transform}),
        ...(item.width === undefined ? {} : {width: item.width}),
        ...(item.fontName === undefined ? {} : {fontName: item.fontName}),
    };
}

function measureUtf8Bytes(value: string): number {
    let bytes = 0;
    for (let index = 0; index < value.length; index += 1) {
        const code = value.charCodeAt(index);
        if (code <= 0x7f) {
            bytes += 1;
        } else if (code <= 0x7ff) {
            bytes += 2;
        } else if (code >= 0xd800 && code <= 0xdbff && index + 1 < value.length) {
            const next = value.charCodeAt(index + 1);
            if (next >= 0xdc00 && next <= 0xdfff) {
                bytes += 4;
                index += 1;
            } else {
                bytes += 3;
            }
        } else {
            bytes += 3;
        }
    }
    return bytes;
}

function formatOutputBudgetMessage(purpose: TPdfjsPageTextPurpose, maxOutputBytes: number) {
    return purpose === 'ocr-probe'
        ? `Existing-text probe output exceeded ${maxOutputBytes} bytes`
        : `Page text output exceeded ${maxOutputBytes} bytes`;
}

function resolveCatalogSeparatorBetweenItems(
    previousRaw: IPdfjsRawTextItem,
    previousText: string,
    currentRaw: IPdfjsRawTextItem,
    currentText: string,
): '' | ' ' | '\n' {
    if (previousText.length === 0 || currentText.length === 0) {
        return '';
    }
    if (/\s$/u.test(previousText) || /^[\s\p{M}]/u.test(currentText)) {
        return '';
    }
    const prevTransform = previousRaw.transform;
    const currTransform = currentRaw.transform;
    if (prevTransform === undefined || currTransform === undefined || prevTransform.length < 6 || currTransform.length < 6) {
        return '';
    }
    const [a = 0, b = 0, c = 0, d = 0, px = 0, py = 0] = prevTransform;
    const cx = currTransform[4] ?? 0;
    const cy = currTransform[5] ?? 0;
    if (![a, b, c, d, px, py, cx, cy].every(Number.isFinite)) {
        return '';
    }
    const prevDir = previousRaw.dir ?? 'ltr';
    const currDir = currentRaw.dir ?? 'ltr';
    if (prevDir !== currDir && (prevDir === 'ttb' || currDir === 'ttb')) {
        return '\n';
    }
    const isVertical = prevDir === 'ttb';
    const advance = isVertical ? previousRaw.height : previousRaw.width;
    if (advance === undefined || !Number.isFinite(advance)) {
        return '';
    }
    const baselineScale = Math.hypot(a, b);
    const fontHeight = Math.hypot(c, d);
    if (baselineScale <= Number.EPSILON || fontHeight <= Number.EPSILON) {
        return '';
    }
    // Vertical (`ttb`) runs advance a quarter-turn clockwise from `(a, b)` by
    // `height` along the column, with column spacing measured perpendicular to
    // that vertical axis against `baselineScale`.
    const ux = (isVertical ? b : a) / baselineScale;
    const uy = (isVertical ? -a : b) / baselineScale;
    const dx = cx - px;
    const dy = cy - py;
    const crossMetric = isVertical ? baselineScale : fontHeight;
    const perpDist = Math.abs(-uy * dx + ux * dy);
    if (perpDist > Math.max(2, crossMetric * 0.65)) {
        return '\n';
    }
    const expectedX = px + ux * advance;
    const expectedY = py + uy * advance;
    const gap = Math.hypot(cx - expectedX, cy - expectedY);
    const tolerance = /\p{M}$/u.test(previousText) ? Math.max(0.75, crossMetric * 0.75) : Math.max(0.75, crossMetric * 0.2);
    return gap > tolerance ? ' ' : '';
}

interface IPreviousNonEmpty {
    raw: IPdfjsRawTextItem;
    text: string;
    endedWithLine: boolean;
}

interface IDeferredBandSegment {
    readonly colMajorText: string;
    rowMajorText: string;
    readonly rowMajorAfter: IPreviousNonEmpty | null;
    readonly band: ICompactCatalogBand;
    vetoed: boolean;
}

interface IBoundedWholePageFinalizer {
    push(raw: IPdfjsRawTextItem): void;
    pushDeferredBand(band: IAdmittedCatalogColumnBand): void;
    getDeferredBands(): readonly IDeferredBandSegment[];
    finish(): string;
}

function appendCatalogItem(
    raw: IPdfjsRawTextItem,
    text: string,
    previousNonEmpty: IPreviousNonEmpty | null,
    parts: string[],
): IPreviousNonEmpty | null {
    if (text.length === 0) {
        if (raw.hasEOL) {
            parts.push('\n');
            if (previousNonEmpty !== null) {
                previousNonEmpty.endedWithLine = true;
            }
        }
        return previousNonEmpty;
    }
    if (previousNonEmpty !== null && !previousNonEmpty.endedWithLine) {
        const separator = resolveCatalogSeparatorBetweenItems(previousNonEmpty.raw, previousNonEmpty.text, raw, text);
        if (separator.length > 0) {
            parts.push(separator);
        }
    }
    parts.push(raw.hasEOL ? `${text}\n` : text);
    return {
        raw,
        text,
        endedWithLine: raw.hasEOL === true,
    };
}

function serializeCatalogBandItems(
    items: readonly IPdfjsRawTextItem[],
    initialPrevious: IPreviousNonEmpty | null,
): {
    text: string;
    after: IPreviousNonEmpty | null;
    firstNonEmpty: {raw: IPdfjsRawTextItem; text: string} | null;
} {
    const pdfjsItems = items.map(toPdfjsTextItem);
    const restored = restorePdfjsRtlItemTexts(pdfjsItems);
    const parts: string[] = [];
    let previous: IPreviousNonEmpty | null = initialPrevious === null ? null : {...initialPrevious};
    let firstNonEmpty: {raw: IPdfjsRawTextItem; text: string} | null = null;
    for (let index = 0; index < items.length; index += 1) {
        const raw = items[index]!;
        const text = raw.actualText === true ? raw.str : restored[index]!;
        if (firstNonEmpty === null && text.length > 0) {
            firstNonEmpty = {raw, text};
        }
        previous = appendCatalogItem(raw, text, previous, parts);
    }
    return {
        text: parts.join(''),
        after: previous,
        firstNonEmpty,
    };
}

/**
 * Bounded streaming finalizer for whole-page `catalog` and `ocr-probe`
 * projections. Flushes every 256 items while carrying one left neighbor and
 * one pending right neighbor for `restorePdfjsRtlItemTexts`, plus the last
 * non-empty item and its EOL flag for catalog separator insertion. Admitted
 * multi-column bands are serialized once in both column-major and row-major
 * form (dropping raw text items immediately) so D12 tagged-table veto checks
 * run only after the primary stream clears `maxOutputBytes`.
 */
function createBoundedWholePageFinalizer(purpose: 'catalog' | 'ocr-probe'): IBoundedWholePageFinalizer {
    const rawTextItems: IPdfjsRawTextItem[] = [];
    const pdfjsItems: IPdfjsTextItem[] = [];
    const segments: Array<string | IDeferredBandSegment> = [];
    const deferredBands: IDeferredBandSegment[] = [];
    let hasLeftHalo = false;
    let currentSegmentText = '';
    let previousNonEmpty: IPreviousNonEmpty | null = null;
    let pendingRowMajorBoundary: IDeferredBandSegment | null = null;

    const flush = (isEnd: boolean) => {
        const count = rawTextItems.length;
        if (count === 0) {
            return;
        }
        const start = hasLeftHalo ? 1 : 0;
        const stop = isEnd ? count : count - 1;
        if (start < stop) {
            const restored = restorePdfjsRtlItemTexts(pdfjsItems);
            const parts: string[] = [];
            for (let index = start; index < stop; index += 1) {
                const raw = rawTextItems[index]!;
                // `/ActualText` items were emitted in logical Unicode order without
                // PDF.js bidi reversal, so they must not pass through RTL undo.
                const text = raw.actualText === true ? raw.str : restored[index]!;
                if (purpose === 'catalog') {
                    if (pendingRowMajorBoundary !== null) {
                        if (text.length === 0) {
                            if (raw.hasEOL) {
                                pendingRowMajorBoundary = null;
                            }
                        } else {
                            const prevAfter = pendingRowMajorBoundary.rowMajorAfter;
                            if (prevAfter !== null && !prevAfter.endedWithLine) {
                                const separator = resolveCatalogSeparatorBetweenItems(prevAfter.raw, prevAfter.text, raw, text);
                                if (separator.length > 0) {
                                    pendingRowMajorBoundary.rowMajorText += separator;
                                }
                            }
                            pendingRowMajorBoundary = null;
                        }
                    }
                    previousNonEmpty = appendCatalogItem(raw, text, previousNonEmpty, parts);
                } else {
                    parts.push(raw.hasEOL ? `${text}\n` : text);
                }
            }
            if (parts.length > 0) {
                currentSegmentText += parts.join('');
            }
        }
        if (isEnd) {
            rawTextItems.length = 0;
            pdfjsItems.length = 0;
            hasLeftHalo = false;
        } else if (count >= 2) {
            rawTextItems.splice(0, count - 2);
            pdfjsItems.splice(0, count - 2);
            hasLeftHalo = true;
        }
    };

    return {
        push(raw) {
            rawTextItems.push(raw);
            pdfjsItems.push(toPdfjsTextItem(raw));
            if (rawTextItems.length >= BOUNDED_ITEM_FLUSH_THRESHOLD) {
                flush(false);
            }
        },
        pushDeferredBand(band) {
            flush(true);
            if (currentSegmentText.length > 0) {
                segments.push(currentSegmentText);
                currentSegmentText = '';
            }
            const colItems = collectBandItemsInColumnOrder(band);
            const rowItems = collectBandItemsInRowOrder(band);
            const beforeForBand: IPreviousNonEmpty | null =
                pendingRowMajorBoundary !== null && previousNonEmpty !== null
                    ? {...previousNonEmpty, endedWithLine: true}
                    : previousNonEmpty;
            const colResult = serializeCatalogBandItems(colItems, beforeForBand);
            if (pendingRowMajorBoundary !== null && colResult.firstNonEmpty !== null) {
                const prevAfter = pendingRowMajorBoundary.rowMajorAfter;
                if (prevAfter !== null && !prevAfter.endedWithLine) {
                    const separator = resolveCatalogSeparatorBetweenItems(
                        prevAfter.raw,
                        prevAfter.text,
                        colResult.firstNonEmpty.raw,
                        colResult.firstNonEmpty.text,
                    );
                    if (separator.length > 0) {
                        pendingRowMajorBoundary.rowMajorText += separator;
                    }
                }
                pendingRowMajorBoundary = null;
            }
            const rowResult = serializeCatalogBandItems(rowItems, beforeForBand);
            const segment: IDeferredBandSegment = {
                colMajorText: colResult.text,
                rowMajorText: rowResult.text,
                rowMajorAfter: rowResult.after,
                band: compactCatalogColumnBand(band),
                vetoed: false,
            };
            segments.push(segment);
            deferredBands.push(segment);
            previousNonEmpty = colResult.after;
            pendingRowMajorBoundary = rowResult.after !== null && !rowResult.after.endedWithLine ? segment : null;
        },
        getDeferredBands() {
            return deferredBands;
        },
        finish() {
            flush(true);
            if (currentSegmentText.length > 0) {
                segments.push(currentSegmentText);
                currentSegmentText = '';
            }
            const output =
                deferredBands.length === 0
                    ? segments.join('')
                    : segments
                          .map((segment) =>
                              typeof segment === 'string' ? segment : segment.vetoed ? segment.rowMajorText : segment.colMajorText,
                          )
                          .join('');
            return purpose === 'catalog' ? normalizeExtractedPageText(output) : output;
        },
    };
}

/**
 * Resolves D12 tagged-table vetoes for all deferred catalog bands after the
 * primary stream finishes within `maxOutputBytes`.
 *
 * - Pages with no admitted bands never call `page.getStructTree()`.
 * - Pages whose structure tree has no `Table` elements never open a second
 *   marked-content pass.
 * - When a second marked-content pass is required, spans are streamed directly
 *   into per-band O(band-cells) trackers with zero whole-page span retention,
 *   enforcing `maxOutputBytes` and cancelling early once all target bands are
 *   vetoed.
 */
/**
 * Upper bound on primary-stream text items for invoking `page.getStructTree()`
 * under the 48/8 MiB text-worker V8 heap limits. PDF.js materializes the full
 * page structure tree in JS memory; pages up to 100,000 items/MCIDs fit within
 * budget, while pathological >100,000-item pages skip `getStructTree()` and
 * conservatively preserve incoming row-major order on candidate bands so the
 * worker never OOMs.
 */
const D12_STRUCT_TREE_MAX_PAGE_ITEMS = 100_000;

async function resolveDeferredBandTableVetoes(
    page: IPdfjsPageTextSource,
    textContentOptions: IPdfjsPageTextOptions,
    deferredBands: readonly IDeferredBandSegment[],
    primaryItemCount: number,
    maxOutputBytes: number | undefined,
    signal: AbortSignal | undefined,
): Promise<{ok: true} | {ok: false; message: string}> {
    if (deferredBands.length === 0 || typeof page.getStructTree !== 'function') {
        return {ok: true};
    }
    if (primaryItemCount > D12_STRUCT_TREE_MAX_PAGE_ITEMS) {
        for (const segment of deferredBands) {
            segment.vetoed = true;
        }
        return {ok: true};
    }

    let tableMcids: Map<string, number>;
    try {
        throwIfAborted(signal);
        const structTree = await page.getStructTree();
        throwIfAborted(signal);
        tableMcids = collectStructTreeTableMcids(structTree);
    } catch (error) {
        if (isPropagatedFailure(error, signal)) {
            throw error;
        }
        return {ok: true};
    }

    if (tableMcids.size === 0) {
        return {ok: true};
    }

    const streamTargets: Array<{
        segment: IDeferredBandSegment;
        tracker: ReturnType<typeof createTaggedTableBandCoverageTracker>;
    }> = [];
    for (const segment of deferredBands) {
        const tracker = createTaggedTableBandCoverageTracker(segment.band, tableMcids);
        if (tracker.checkInlineMcids()) {
            segment.vetoed = true;
            continue;
        }
        if (segment.band.hasInlineMcids) {
            continue;
        }
        streamTargets.push({segment, tracker});
    }

    if (streamTargets.length === 0) {
        return {ok: true};
    }

    const markedOptions: IPdfjsPageTextOptions = {
        ...textContentOptions,
        includeMarkedContent: true,
    };
    const stack: Array<string | null> = [];
    const activeTableIds: number[] = [];
    let remainingTargets = streamTargets.length;
    let scannedBytes = 0;

    const inspectItems = (
        items: ReadonlyArray<IPdfjsRawTextItem | IPdfjsRawMarkedContentItem>,
    ): 'continue' | 'done' | 'budget-exceeded' => {
        for (const item of items) {
            if (!isTextItem(item)) {
                applyMarkedContentMarker(stack, item);
                continue;
            }
            if (maxOutputBytes !== undefined) {
                scannedBytes += measureUtf8Bytes(item.str) + (item.hasEOL ? 1 : 0);
                if (scannedBytes > maxOutputBytes) {
                    return 'budget-exceeded';
                }
            }
            if (item.str.trim().length === 0 || item.transform === undefined || item.transform.length < 6) {
                continue;
            }
            activeTableIds.length = 0;
            for (const id of stack) {
                if (id !== null) {
                    const tableId = tableMcids.get(id);
                    if (tableId !== undefined && !activeTableIds.includes(tableId)) {
                        activeTableIds.push(tableId);
                    }
                }
            }
            if (activeTableIds.length === 0) {
                continue;
            }
            const x = item.transform[4]!;
            const y = item.transform[5]!;
            const width = item.width ?? 0;
            if (!Number.isFinite(x) || !Number.isFinite(y) || !Number.isFinite(width)) {
                continue;
            }
            const xMin = Math.min(x, x + width);
            const xMax = Math.max(x, x + width);
            for (const target of streamTargets) {
                if (target.segment.vetoed) {
                    continue;
                }
                if (target.tracker.observeSpan(y, xMin, xMax, activeTableIds)) {
                    target.segment.vetoed = true;
                    remainingTargets -= 1;
                }
            }
            if (remainingTargets === 0) {
                return 'done';
            }
        }
        return 'continue';
    };

    try {
        if (typeof page.streamTextContent === 'function') {
            const reader = page.streamTextContent(markedOptions).getReader();
            const cancelReader = (reason: unknown) => {
                const errorReason = reason instanceof Error ? reason : new Error(getErrorMessage(reason));
                return reader.cancel(errorReason).catch(() => undefined);
            };
            const onAbort = () => {
                void cancelReader(signal?.reason instanceof Error ? signal.reason : createAbortError());
            };
            signal?.addEventListener('abort', onAbort, {once: true});
            try {
                while (true) {
                    throwIfAborted(signal);
                    const {value, done} = await reader.read();
                    throwIfAborted(signal);
                    if (done) {
                        break;
                    }
                    const step = inspectItems(value.items);
                    if (step === 'budget-exceeded') {
                        const message = formatOutputBudgetMessage('catalog', maxOutputBytes!);
                        await cancelReader(new Error(message));
                        return {ok: false, message};
                    }
                    if (step === 'done') {
                        await cancelReader(new Error('All tagged-table band vetoes resolved'));
                        break;
                    }
                }
            } catch (error) {
                await cancelReader(error);
                throw error;
            } finally {
                signal?.removeEventListener('abort', onAbort);
                reader.releaseLock();
            }
        } else {
            const content = await page.getTextContent(markedOptions);
            throwIfAborted(signal);
            const step = inspectItems(content.items);
            if (step === 'budget-exceeded') {
                return {ok: false, message: formatOutputBudgetMessage('catalog', maxOutputBytes!)};
            }
        }
    } catch (error) {
        if (isPropagatedFailure(error, signal)) {
            throw error;
        }
    }

    return {ok: true};
}

/**
 * Joins whole-page MediaBox items while preserving meaningful spacing, line
 * breaks, logical `/ActualText` replacements, EVB mirrored-RTL repair, and
 * catalog multi-column reading order (with tagged-table veto).
 */
async function collectWholePageText(
    page: IPdfjsPageTextSource,
    textContentOptions: IPdfjsPageTextOptions,
    items: ReadonlyArray<IPdfjsRawTextItem | IPdfjsRawMarkedContentItem>,
    purpose: 'catalog' | 'ocr-probe',
    signal: AbortSignal | undefined,
    yieldControl: IReadPdfjsPageTextOptions['yieldControl'],
    maxOutputBytes: number | undefined,
): Promise<{ok: true; text: string} | {ok: false; message: string}> {
    const finalizer = createBoundedWholePageFinalizer(purpose);
    const readingOrder =
        purpose === 'catalog'
            ? createCatalogReadingOrderController({
                  emitItem: (raw) => finalizer.push(raw),
                  emitAdmittedBand: (band) => finalizer.pushDeferredBand(band),
              })
            : null;
    const markedStack: Array<string | null> = [];
    let accumulatedBytes = 0;
    let primaryItemCount = 0;
    for (let index = 0; index < items.length; index += ITEM_YIELD_BATCH_SIZE) {
        throwIfAborted(signal);
        const end = Math.min(index + ITEM_YIELD_BATCH_SIZE, items.length);
        for (let cursor = index; cursor < end; cursor += 1) {
            const item = items[cursor]!;
            if (!isTextItem(item)) {
                applyMarkedContentMarker(markedStack, item);
                continue;
            }
            primaryItemCount += 1;
            if (maxOutputBytes !== undefined) {
                accumulatedBytes += measureUtf8Bytes(item.str) + (item.hasEOL ? 1 : 0);
                if (accumulatedBytes > maxOutputBytes) {
                    return {
                        ok: false,
                        message: formatOutputBudgetMessage(purpose, maxOutputBytes),
                    };
                }
            }
            if (readingOrder !== null) {
                readingOrder.pushItem(item, activeMarkedContentIds(markedStack));
            } else {
                finalizer.push(item);
            }
        }
        if (yieldControl && end < items.length) {
            await yieldControl();
            throwIfAborted(signal);
        }
    }

    if (readingOrder !== null) {
        readingOrder.finish();
        const vetoResolution = await resolveDeferredBandTableVetoes(
            page,
            textContentOptions,
            finalizer.getDeferredBands(),
            primaryItemCount,
            maxOutputBytes,
            signal,
        );
        if (!vetoResolution.ok) {
            return vetoResolution;
        }
    }
    const finalText = finalizer.finish();
    if (maxOutputBytes !== undefined && measureUtf8Bytes(finalText) > maxOutputBytes) {
        return {
            ok: false,
            message: formatOutputBudgetMessage(purpose, maxOutputBytes),
        };
    }
    return {
        ok: true,
        text: finalText,
    };
}

/**
 * Streams whole-page MediaBox + `/ActualText` + annotation appearance chunks
 * incrementally, enforcing `maxOutputBytes` before items are retained and
 * cancelling the PDF.js reader immediately once the budget is exceeded or
 * aborted.
 */
async function streamWholePageText(
    page: IPdfjsPageTextSource,
    textContentOptions: IPdfjsPageTextOptions,
    options: IReadPdfjsPageTextOptions & {purpose: 'catalog' | 'ocr-probe'},
): Promise<TPdfjsPageTextResult> {
    const stream = page.streamTextContent!(textContentOptions);
    const reader = stream.getReader();
    const {purpose, signal, yieldControl, maxOutputBytes} = options;
    const finalizer = createBoundedWholePageFinalizer(purpose);
    const readingOrder =
        purpose === 'catalog'
            ? createCatalogReadingOrderController({
                  emitItem: (raw) => finalizer.push(raw),
                  emitAdmittedBand: (band) => finalizer.pushDeferredBand(band),
              })
            : null;
    const markedStack: Array<string | null> = [];
    let accumulatedBytes = 0;
    let primaryItemCount = 0;
    const cancelReader = (reason: unknown) => {
        const errorReason = reason instanceof Error ? reason : new Error(getErrorMessage(reason));
        return reader.cancel(errorReason).catch(() => undefined);
    };
    const onAbort = () => {
        void cancelReader(signal?.reason instanceof Error ? signal.reason : createAbortError());
    };
    signal?.addEventListener('abort', onAbort, {once: true});
    try {
        while (true) {
            throwIfAborted(signal);
            const {value, done} = await reader.read();
            throwIfAborted(signal);
            if (done) {
                break;
            }
            if (value.hasUnsupportedActualText === true) {
                const message = 'Page contains /ActualText that cannot be associated with a source text span';
                await cancelReader(new Error(message));
                return {
                    status: 'unavailable',
                    reason: 'unsupported-actual-text',
                    message,
                };
            }
            for (const item of value.items) {
                if (!isTextItem(item)) {
                    applyMarkedContentMarker(markedStack, item);
                    continue;
                }
                primaryItemCount += 1;
                if (maxOutputBytes !== undefined) {
                    accumulatedBytes += measureUtf8Bytes(item.str) + (item.hasEOL ? 1 : 0);
                    if (accumulatedBytes > maxOutputBytes) {
                        const message = formatOutputBudgetMessage(purpose, maxOutputBytes);
                        await cancelReader(new Error(message));
                        return {
                            status: 'unavailable',
                            reason: 'output-budget-exceeded',
                            message,
                        };
                    }
                }
                if (readingOrder !== null) {
                    readingOrder.pushItem(item, activeMarkedContentIds(markedStack));
                } else {
                    finalizer.push(item);
                }
            }
            if (yieldControl) {
                await yieldControl();
                throwIfAborted(signal);
            }
        }
    } catch (error) {
        await cancelReader(error);
        throw error;
    } finally {
        signal?.removeEventListener('abort', onAbort);
        reader.releaseLock();
    }

    if (readingOrder !== null) {
        readingOrder.finish();
        const vetoResolution = await resolveDeferredBandTableVetoes(
            page,
            textContentOptions,
            finalizer.getDeferredBands(),
            primaryItemCount,
            maxOutputBytes,
            signal,
        );
        if (!vetoResolution.ok) {
            return {
                status: 'unavailable',
                reason: 'output-budget-exceeded',
                message: vetoResolution.message,
            };
        }
    }
    const finalText = finalizer.finish();
    if (maxOutputBytes !== undefined && measureUtf8Bytes(finalText) > maxOutputBytes) {
        return {
            status: 'unavailable',
            reason: 'output-budget-exceeded',
            message: formatOutputBudgetMessage(purpose, maxOutputBytes),
        };
    }
    return {
        status: 'available',
        text: finalText,
    };
}

function visibleSearchItemIntersects(
    item: IPdfjsRawTextItem,
    visibleBox: IPdfjsPageViewBox | undefined,
    styles: Readonly<Record<string, IPdfjsRawTextStyle>>,
): boolean {
    if (visibleBox === undefined || item.transform === undefined || item.width === undefined || item.height === undefined) {
        return true;
    }
    const rawStyle = styles[item.fontName ?? ''];
    const normalizedStyle =
        rawStyle === undefined
            ? undefined
            : {
                  ...(rawStyle.vertical === undefined ? {} : {vertical: rawStyle.vertical}),
                  ...(rawStyle.ascent === undefined ? {} : {ascent: rawStyle.ascent}),
                  ...(rawStyle.descent === undefined ? {} : {descent: rawStyle.descent}),
              };
    return pdfjsTextItemIntersectsBox(
        visibleBox,
        {
            str: item.str,
            transform: item.transform,
            width: item.width,
            height: item.height,
        },
        normalizedStyle,
    );
}

interface IBoundedVisibleSearchAccumulator {
    accept(item: IPdfjsRawTextItem): void;
    carryRejectedLineBreak(): void;
    finish(): {readonly text: string; readonly hasVerticalText: boolean};
}

/**
 * Bounded visible text-only accumulator sharing `createPositionedPdfjsGlyphMerger`
 * and `createSearchablePageTextSerializer` with the mapped search path.
 * Keeps one raw neighbor on each side of each 256-item batch so RTL repair,
 * glyph merging, and rejected-item EOL propagation match whole-page assembly
 * while staying within strict 48/8 MiB V8 worker limits on 100k-item pages.
 */
function createBoundedVisibleSearchAccumulator(): IBoundedVisibleSearchAccumulator {
    const rawBuffer: IPdfjsTextItem[] = [];
    const serializer = createSearchablePageTextSerializer();
    const merger = createPositionedPdfjsGlyphMerger<IPdfjsTextItem>((mergedItem) => {
        serializer.appendItem(mergedItem);
    });
    let hasLeftHalo = false;
    let hasVerticalText = false;

    const flush = (isEnd: boolean) => {
        const count = rawBuffer.length;
        if (count === 0) {
            return;
        }
        const start = hasLeftHalo ? 1 : 0;
        const stop = isEnd ? count : count - 1;
        if (start < stop) {
            const restored = restorePdfjsRtlItemTexts(rawBuffer);
            for (let index = start; index < stop; index += 1) {
                const item = rawBuffer[index]!;
                hasVerticalText ||= item.dir === 'ttb';
                merger.push(item, restored[index]!);
            }
        }
        if (isEnd) {
            rawBuffer.length = 0;
            hasLeftHalo = false;
            merger.finish();
        } else if (count >= 2) {
            rawBuffer.splice(0, count - 2);
            hasLeftHalo = true;
        }
    };

    return {
        accept(raw) {
            const item = toPdfjsTextItem(raw);
            hasVerticalText ||= item.dir === 'ttb';
            rawBuffer.push(item);
            if (rawBuffer.length >= BOUNDED_ITEM_FLUSH_THRESHOLD) {
                flush(false);
            }
        },
        carryRejectedLineBreak() {
            // `flush(false)` always leaves the latest accepted item unflushed
            // at the tail of `rawBuffer`, so carrying a rejected item's EOL
            // onto it updates its `separatorAfter` before RTL/merge evaluation.
            const pendingItem = rawBuffer.at(-1);
            if (pendingItem !== undefined) {
                pendingItem.separatorAfter = 'line';
            }
        },
        finish() {
            flush(true);
            return {
                text: serializer.finishNormalized(),
                hasVerticalText,
            };
        },
    };
}

/**
 * Positive proof that a page carries only EVB's own OCR text layer (no painted
 * text, no non-EVB hidden text streams, and no uncertain/unsupported inspection
 * outcome). Required before bypassing PDF.js extraction with decoded EVB lines.
 */
export function isPureEvbOcrVisibility(
    visibility:
        | {
              evbOcrLayer?: boolean;
              paintedText?: boolean;
              hiddenText?: boolean;
              uncertain?: string | null;
              unsupported?: string | null;
          }
        | null
        | undefined,
): boolean {
    return (
        visibility?.evbOcrLayer === true &&
        visibility.paintedText !== true &&
        visibility.hiddenText !== true &&
        (visibility.uncertain ?? null) === null &&
        (visibility.unsupported ?? null) === null
    );
}

async function readVisibleSearchProjection(page: IPdfjsPageTextSource, options: IReadPdfjsPageTextOptions): Promise<TPdfjsPageTextResult> {
    const {ops, visibility, evbLayer, cropStatus, maxOutputBytes, signal, yieldControl} = options;
    const pageBox = getPdfjsPageViewBox(page);
    const {pageWidth, pageHeight} = pageBox;

    // Pure EVB OCR layers can only substitute unpositioned full lines when the
    // page is proven uncropped; an effective or unknown crop keeps clipped text.
    if (evbLayer !== undefined && cropStatus === 'uncropped' && isPureEvbOcrVisibility(visibility)) {
        if (maxOutputBytes !== undefined && measureUtf8Bytes(evbLayer.text) > maxOutputBytes) {
            return {
                status: 'unavailable',
                reason: 'output-budget-exceeded',
                message: formatOutputBudgetMessage('visible-search', maxOutputBytes),
            };
        }
        return {
            status: 'available',
            text: evbLayer.text,
        };
    }

    let operatorCandidate:
        | {
              words: IOcrWord[];
              pageWidth: number;
              pageHeight: number;
              croppedText?: true;
          }
        | undefined;
    if (ops !== undefined && typeof page.getOperatorList === 'function') {
        const operatorList = await page.getOperatorList();
        throwIfAborted(signal);
        const allWords = extractPdfjsWordBoxesFromOperatorList(operatorList, pageBox, ops);
        const words = allWords.filter((word) => {
            const centerX = word.x + word.width / 2;
            const centerY = word.y + word.height / 2;
            return centerX >= 0 && centerX <= pageWidth && centerY >= 0 && centerY <= pageHeight;
        });
        operatorCandidate = {
            words,
            pageWidth,
            pageHeight,
            ...(words.length < allWords.length ? {croppedText: true as const} : {}),
        };
    }

    throwIfAborted(signal);
    // Visible search always uses PDF.js's default view box (CropBox ∩ MediaBox)
    // and never opts into whole-page MediaBox or ActualText substitution.
    const visibleTextOptions: IPdfjsPageTextOptions = {
        includeMarkedContent: true,
        disableNormalization: true,
        textBox: 'view',
    };
    const visibleBox: IPdfjsPageViewBox | undefined = pageWidth > 0 && pageHeight > 0 ? pageBox : undefined;
    const accumulator = createBoundedVisibleSearchAccumulator();
    let hiddenItems = 0;
    let accumulatedBytes = 0;

    if (typeof page.streamTextContent === 'function') {
        const stream = page.streamTextContent(visibleTextOptions);
        const reader = stream.getReader();
        const mergedStyles: Record<string, IPdfjsRawTextStyle> = {};
        const cancelReader = (reason: unknown) => {
            const errorReason = reason instanceof Error ? reason : new Error(getErrorMessage(reason));
            return reader.cancel(errorReason).catch(() => undefined);
        };
        const onAbort = () => {
            void cancelReader(signal?.reason instanceof Error ? signal.reason : createAbortError());
        };
        signal?.addEventListener('abort', onAbort, {once: true});
        try {
            while (true) {
                throwIfAborted(signal);
                const {value, done} = await reader.read();
                throwIfAborted(signal);
                if (done) {
                    break;
                }
                if (value.styles) {
                    Object.assign(mergedStyles, value.styles);
                }
                for (const item of value.items) {
                    if (!isTextItem(item)) {
                        continue;
                    }
                    if (!visibleSearchItemIntersects(item, visibleBox, mergedStyles)) {
                        if (item.hasEOL) {
                            accumulator.carryRejectedLineBreak();
                        }
                        hiddenItems += 1;
                        continue;
                    }
                    if (maxOutputBytes !== undefined) {
                        accumulatedBytes += measureUtf8Bytes(item.str) + (item.hasEOL ? 1 : 0);
                        if (accumulatedBytes > maxOutputBytes) {
                            const message = formatOutputBudgetMessage('visible-search', maxOutputBytes);
                            await cancelReader(new Error(message));
                            return {
                                status: 'unavailable',
                                reason: 'output-budget-exceeded',
                                message,
                            };
                        }
                    }
                    accumulator.accept(item);
                }
                if (yieldControl) {
                    await yieldControl();
                    throwIfAborted(signal);
                }
            }
        } catch (error) {
            await cancelReader(error);
            throw error;
        } finally {
            signal?.removeEventListener('abort', onAbort);
            reader.releaseLock();
        }
    } else {
        const content = await page.getTextContent(visibleTextOptions);
        throwIfAborted(signal);
        const styles = content.styles ?? {};
        for (let index = 0; index < content.items.length; index += ITEM_YIELD_BATCH_SIZE) {
            const end = Math.min(index + ITEM_YIELD_BATCH_SIZE, content.items.length);
            for (let cursor = index; cursor < end; cursor += 1) {
                const item = content.items[cursor]!;
                if (!isTextItem(item)) {
                    continue;
                }
                if (!visibleSearchItemIntersects(item, visibleBox, styles)) {
                    if (item.hasEOL) {
                        accumulator.carryRejectedLineBreak();
                    }
                    hiddenItems += 1;
                    continue;
                }
                if (maxOutputBytes !== undefined) {
                    accumulatedBytes += measureUtf8Bytes(item.str) + (item.hasEOL ? 1 : 0);
                    if (accumulatedBytes > maxOutputBytes) {
                        return {
                            status: 'unavailable',
                            reason: 'output-budget-exceeded',
                            message: formatOutputBudgetMessage('visible-search', maxOutputBytes),
                        };
                    }
                }
                accumulator.accept(item);
            }
            if (yieldControl && end < content.items.length) {
                await yieldControl();
                throwIfAborted(signal);
            }
        }
    }

    const {text: assembledText, hasVerticalText} = accumulator.finish();

    if (maxOutputBytes !== undefined && measureUtf8Bytes(assembledText) > maxOutputBytes) {
        return {
            status: 'unavailable',
            reason: 'output-budget-exceeded',
            message: formatOutputBudgetMessage('visible-search', maxOutputBytes),
        };
    }

    // D14: positioned selectable items always decide canonical visible text on
    // every host. Operator boxes supply optional highlight geometry only when
    // every word maps monotonically and completely onto `assembledText`.
    const attachedOperatorGeometry =
        operatorCandidate !== undefined &&
        !hasVerticalText &&
        pageWidth > 0 &&
        pageHeight > 0 &&
        !hasRightToLeftSearchText(assembledText) &&
        !operatorCandidate.words.some((word) => hasRightToLeftSearchText(word.text)) &&
        canAttachOperatorWordsToCanonicalText(assembledText, operatorCandidate.words)
            ? operatorCandidate
            : undefined;

    return {
        status: 'available',
        text: assembledText,
        ...(attachedOperatorGeometry === undefined
            ? {}
            : {
                  words: attachedOperatorGeometry.words,
                  pageWidth: attachedOperatorGeometry.pageWidth,
                  pageHeight: attachedOperatorGeometry.pageHeight,
              }),
        ...(attachedOperatorGeometry?.croppedText || hiddenItems > 0 ? {croppedText: true as const} : {}),
    };
}

/**
 * Shared, host-free PDF.js page text reader with one explicit projection per
 * consumer purpose:
 *
 * - `ocr-probe`: whole-page MediaBox + opt-in `/ActualText`, preserving
 *   meaningful spacing, line breaks, and logical RTL order for OCR supersession.
 * - `catalog`: whole-page MediaBox + opt-in `/ActualText`, multi-column prose
 *   reading order with tagged-table veto (or caller-supplied decoded pure EVB
 *   OCR layer + layout when no painted text is present).
 * - `visible-search`: visible view box (`CropBox ∩ MediaBox`), positioned item
 *   clipping as canonical text on every host, and optional operator-list word
 *   boxes only when every word maps monotonically and completely onto canonical
 *   offsets.
 *
 * Never mutates `page.view`, viewport, or render defaults. Extraction failures
 * return `{status: 'unavailable', reason, message}` (never `|| ''`), while
 * abort, stale-revision, and unproven-termination errors propagate.
 */
export async function readPdfjsPageText(page: IPdfjsPageTextSource, options: IReadPdfjsPageTextOptions): Promise<TPdfjsPageTextResult> {
    throwIfAborted(options.signal);
    try {
        if (options.purpose === 'visible-search') {
            return await readVisibleSearchProjection(page, options);
        }

        if (options.purpose === 'catalog' && options.evbLayer !== undefined && isPureEvbOcrVisibility(options.visibility)) {
            if (options.maxOutputBytes !== undefined && measureUtf8Bytes(options.evbLayer.text) > options.maxOutputBytes) {
                return {
                    status: 'unavailable',
                    reason: 'output-budget-exceeded',
                    message: formatOutputBudgetMessage('catalog', options.maxOutputBytes),
                };
            }
            return {
                status: 'available',
                text: options.evbLayer.text,
                ...(options.evbLayer.layout === undefined ? {} : {layout: options.evbLayer.layout}),
            };
        }

        const textContentOptions: IPdfjsPageTextOptions = {
            textBox: 'media',
            applyActualText: true,
            includeAnnotationText: true,
            disableNormalization: true,
        };

        if (typeof page.streamTextContent === 'function') {
            return await streamWholePageText(page, textContentOptions, {
                ...options,
                purpose: options.purpose,
            });
        }

        const content = await page.getTextContent(textContentOptions);
        throwIfAborted(options.signal);

        if (content.hasUnsupportedActualText === true) {
            return {
                status: 'unavailable',
                reason: 'unsupported-actual-text',
                message: 'Page contains /ActualText that cannot be associated with a source text span',
            };
        }

        const collected = await collectWholePageText(
            page,
            textContentOptions,
            content.items,
            options.purpose,
            options.signal,
            options.yieldControl,
            options.maxOutputBytes,
        );
        if (!collected.ok) {
            return {
                status: 'unavailable',
                reason: 'output-budget-exceeded',
                message: collected.message,
            };
        }
        return {
            status: 'available',
            text: collected.text,
        };
    } catch (error) {
        if (isPropagatedFailure(error, options.signal)) {
            if (options.signal?.aborted && !isAbortError(error)) {
                throw options.signal.reason instanceof Error ? options.signal.reason : createAbortError();
            }
            throw error;
        }
        return {
            status: 'unavailable',
            reason: 'extraction-failed',
            message: getErrorMessage(error),
        };
    }
}
