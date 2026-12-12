import type { MaybeRefOrGetter } from 'vue';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import type { TPdfViewMode, TPdfViewRotation, TFitMode, TZoomMode } from '@contracts/shared';
import { BrowserLogger } from '@app/utils/browserLogger';
import {
    doesPdfFitHeightReserveHorizontalScrollbar,
    doesSingleRowFitHeightOverflowWidth,
    getPageRowBoundsForViewMode,
    normalizePageMetrics,
    resolveCurrentSpreadBaseWidth,
    resolveFitAvailableHeight,
    resolveFitAvailableWidth,
    resolveFitHeightRowScale,
    resolvePdfFitHeightTrackOverflowSummary,
    resolvePdfFitWidthDimensions as resolveSharedPdfFitWidthDimensions,
    resolvePdfFitWidthRowWidths,
    DOCUMENT_PAGE_GUTTER_PX,
    readScrollbarGutterThickness,
    type IPdfFitHeightTrackOverflowSummary,
} from '@app/modules/document-viewer/public';
import { resolveDocumentBaseMetric } from '@app/modules/pdf-viewer/engine/pdfPageLayout';
import { clampPdfFitScale, resolvePdfZoomScale } from '@app/modules/pdf-viewer/runtime/zoom/resolvePdfZoomScale';

interface IFitScalePageOptions {
    page?: number | null | undefined;
}

export const usePdfScale = (
    zoom: MaybeRefOrGetter<number>,
    zoomMode: MaybeRefOrGetter<TZoomMode>,
    fitMode: MaybeRefOrGetter<TFitMode>,
    viewMode: MaybeRefOrGetter<TPdfViewMode>,
    viewRotation: MaybeRefOrGetter<TPdfViewRotation>,
    numPages: MaybeRefOrGetter<number>,
    pageMetrics: MaybeRefOrGetter<IPdfPageMetric[]>,
    pageMetricsVersion: MaybeRefOrGetter<number>,
    basePageWidth: MaybeRefOrGetter<number | null>,
    basePageHeight: MaybeRefOrGetter<number | null>,
    currentPage: MaybeRefOrGetter<number>,
    continuousScroll: MaybeRefOrGetter<boolean> = false,
    equalizePageWidths: MaybeRefOrGetter<boolean> = false,
) => {
    const fitWidthScale = ref(1);
    const perRowFitHeightTarget = ref<number | null>(null);
    const lastFitScaleSignature = ref<string | null>(null);

    const isPerRowFitHeight = computed(
        () => toValue(zoomMode) === 'fit-height' && toValue(continuousScroll) && !toValue(equalizePageWidths),
    );

    const effectiveScale = computed(
        () =>
            resolvePdfZoomScale({
                zoomMode: toValue(zoomMode),
                fitMode: toValue(fitMode),
                manualZoom: toValue(zoom),
                fitScale: fitWidthScale.value,
            }).effectiveScale,
    );

    // Key layout, virtualization, and raster demand on this instead of a
    // scrolling per-row `%` readout so plain scrolls never invalidate demand.
    const layoutScaleKey = computed(() =>
        isPerRowFitHeight.value && perRowFitHeightTarget.value !== null
            ? `per-row-height:${perRowFitHeightTarget.value.toFixed(3)}`
            : `uniform:${effectiveScale.value}`,
    );

    const containerStyle = computed(() => {
        return {
            padding: `${DOCUMENT_PAGE_GUTTER_PX}px`,
            gap: `${DOCUMENT_PAGE_GUTTER_PX}px`,
        };
    });

    const scaledMargin = computed(() => DOCUMENT_PAGE_GUTTER_PX);

    let normalizedMetricsCacheKey = '';
    let normalizedMetricsCacheValue: IPdfPageMetric[] = [];

    function getNormalizedPageMetrics() {
        const totalPages = toValue(numPages);
        const fallbackWidth = toValue(basePageWidth);
        const fallbackHeight = toValue(basePageHeight);
        const cacheKey = [
            toValue(pageMetricsVersion),
            totalPages,
            fallbackWidth ?? 'null',
            fallbackHeight ?? 'null',
            toValue(viewRotation),
            toValue(equalizePageWidths) ? 1 : 0,
        ].join('|');

        if (cacheKey === normalizedMetricsCacheKey) {
            return normalizedMetricsCacheValue;
        }

        normalizedMetricsCacheKey = cacheKey;
        normalizedMetricsCacheValue = normalizePageMetrics({
            pageMetrics: toValue(pageMetrics),
            totalPages,
            fallbackWidth,
            fallbackHeight,
            viewRotation: toValue(viewRotation),
            equalizeWidths: toValue(equalizePageWidths),
        });
        return normalizedMetricsCacheValue;
    }

    function resolveFitScalePage(options?: IFitScalePageOptions) {
        const page = options?.page ?? toValue(currentPage);
        if (!Number.isFinite(page)) {
            return requirePageNumber(Math.max(1, toValue(currentPage)));
        }

        return requirePageNumber(Math.max(1, Math.trunc(page)));
    }

    let equalizedFitHeightCacheKey = '';
    let equalizedFitHeightBase = 0;

    function getEqualizedFitHeightBaseDimension(normalizedPageMetrics: IPdfPageMetric[], documentBaseHeight: number) {
        const cacheKey = `${normalizedMetricsCacheKey}|${toValue(viewMode)}|${documentBaseHeight}`;
        if (equalizedFitHeightCacheKey !== cacheKey) {
            equalizedFitHeightCacheKey = cacheKey;
            equalizedFitHeightBase =
                resolvePdfFitHeightTrackOverflowSummary({
                    metrics: normalizedPageMetrics,
                    viewMode: toValue(viewMode),
                    totalPages: toValue(numPages),
                    rawWidth: 0,
                    equalizeWidths: true,
                }).uniformRowHeight ?? documentBaseHeight;
        }
        return equalizedFitHeightBase;
    }

    function resolveFitHeightBaseDimension(normalizedPageMetrics: IPdfPageMetric[], documentBaseHeight: number, page: TPageNumber) {
        if (toValue(equalizePageWidths)) {
            return getEqualizedFitHeightBaseDimension(normalizedPageMetrics, documentBaseHeight);
        }

        // Fit-height is anchored to the visible page row. In facing modes the
        // row is the unit the user is paging through, so the taller page in
        // the active spread must define the scale.
        const totalPages = toValue(numPages);
        const rowBounds = getPageRowBoundsForViewMode({
            pageNumber: page,
            viewMode: toValue(viewMode),
            totalPages,
        });
        let rowHeight = 0;

        for (let rowPage = Number(rowBounds.start); rowPage <= rowBounds.end; rowPage += 1) {
            rowHeight = Math.max(rowHeight, normalizedPageMetrics[rowPage - 1]?.height ?? 0);
        }

        return rowHeight > 0 ? rowHeight : documentBaseHeight;
    }

    function getFitRawSize(container: HTMLElement, mode: TFitMode, scalePage?: TPageNumber) {
        if (mode !== 'height') {
            return container.clientWidth;
        }
        // clientHeight rounds fractional CSS pixels up at some UI zoom
        // levels. Fit inside the physical box or Chromium still exposes
        // a subpixel scroll range and paints a vertical scrollbar.
        const baseRawHeight = Math.min(container.clientHeight, Math.floor(container.getBoundingClientRect().height));
        // While opening suppresses overflow (`overflow: hidden`), classic
        // scrollbars are not yet subtracted from `clientHeight`. Subtract the
        // reserved horizontal bar thickness so initial fit and placement match
        // the opening frame and arrived viewport height (S3).
        if (
            container.style?.overflow === 'hidden' &&
            toValue(zoomMode) === 'fit-height' &&
            scalePage !== undefined &&
            shouldReserveFitHeightHorizontalScrollbar(container, scalePage)
        ) {
            const style = typeof getComputedStyle === 'function' ? getComputedStyle(container) : null;
            const px = (value: string | undefined) => Number.parseFloat(value ?? '') || 0;
            const offsetHeight = typeof container.offsetHeight === 'number' ? container.offsetHeight : container.clientHeight;
            const bar = readScrollbarGutterThickness(container);
            const shown = Math.max(0, offsetHeight - container.clientHeight - px(style?.borderTopWidth) - px(style?.borderBottomWidth));
            return Math.max(0, baseRawHeight - Math.max(0, bar - shown));
        }
        return baseRawHeight;
    }

    function getFitAvailableSize(rawSize: number, mode: TFitMode, page: TPageNumber) {
        if (mode === 'height') {
            return resolveFitAvailableHeight(rawSize);
        }

        const row = getPageRowBoundsForViewMode({
            pageNumber: page,
            viewMode: toValue(viewMode),
            totalPages: toValue(numPages),
        });
        const columns = row.end - row.start + 1;
        return resolveFitAvailableWidth(rawSize, columns);
    }

    let fitHeightOverflowCacheKey = '';
    let fitHeightOverflowSummary: IPdfFitHeightTrackOverflowSummary | null = null;

    function getFitHeightTrackOverflowSummary(metrics: IPdfPageMetric[], rawWidth: number) {
        const cacheKey = `${normalizedMetricsCacheKey}|${toValue(viewMode)}|${Math.round(rawWidth)}`;
        if (fitHeightOverflowCacheKey !== cacheKey || !fitHeightOverflowSummary) {
            fitHeightOverflowCacheKey = cacheKey;
            fitHeightOverflowSummary = resolvePdfFitHeightTrackOverflowSummary({
                metrics,
                viewMode: toValue(viewMode),
                totalPages: toValue(numPages),
                rawWidth,
                equalizeWidths: toValue(equalizePageWidths),
            });
        }
        return fitHeightOverflowSummary;
    }

    /**
     * Output 1 of the horizontal policy (§5.2): whether classic scrollbars must
     * reserve a horizontal bar before solving the Fit Height scale (I5).
     */
    function shouldReserveFitHeightHorizontalScrollbar(container: HTMLElement, page: TPageNumber) {
        const metrics = getNormalizedPageMetrics();
        const height = resolveDocumentBaseMetric(metrics, 'height');
        const width = resolveCurrentSpreadBaseWidth(metrics, toValue(viewMode), toValue(numPages), page);
        if (!height || !width) {
            return false;
        }

        const unobstructedRawHeight = Math.floor(container.getBoundingClientRect().height);
        if (toValue(continuousScroll)) {
            const summary = getFitHeightTrackOverflowSummary(metrics, container.clientWidth);
            return doesPdfFitHeightReserveHorizontalScrollbar(summary, resolveFitAvailableHeight(unobstructedRawHeight));
        }

        const row = getPageRowBoundsForViewMode({
            pageNumber: page,
            viewMode: toValue(viewMode),
            totalPages: toValue(numPages),
        });
        return doesSingleRowFitHeightOverflowWidth({
            rowWidth: width,
            rowHeight: resolveFitHeightBaseDimension(metrics, height, page),
            columns: row.end - row.start + 1,
            rawWidth: container.clientWidth,
            unobstructedRawHeight,
        });
    }

    function doesFitHeightSpreadFitWidth(container: HTMLElement, page: TPageNumber) {
        const metrics = getNormalizedPageMetrics();
        const height = resolveDocumentBaseMetric(metrics, 'height');
        const width = resolveCurrentSpreadBaseWidth(metrics, toValue(viewMode), toValue(numPages), page);
        if (!height || !width) {
            return false;
        }
        return !shouldReserveFitHeightHorizontalScrollbar(container, page);
    }

    function getScaleForPage(pageNumber: TPageNumber) {
        if (!isPerRowFitHeight.value || perRowFitHeightTarget.value === null) {
            return effectiveScale.value;
        }
        const metrics = getNormalizedPageMetrics();
        const height = resolveDocumentBaseMetric(metrics, 'height');
        if (!height) {
            return effectiveScale.value;
        }
        const rowHeight = resolveFitHeightBaseDimension(metrics, height, pageNumber);
        return resolveFitHeightRowScale(perRowFitHeightTarget.value, rowHeight, effectiveScale.value);
    }

    let widthRowsCacheKey = '';
    let widthRows = new Map<number, number>();

    function getFitWidthRowWidths(metrics: IPdfPageMetric[]) {
        const cacheKey = `${normalizedMetricsCacheKey}|${toValue(viewMode)}`;
        if (widthRowsCacheKey !== cacheKey) {
            widthRowsCacheKey = cacheKey;
            widthRows = resolvePdfFitWidthRowWidths({
                metrics,
                viewMode: toValue(viewMode),
                totalPages: toValue(numPages),
            });
        }
        return widthRows;
    }

    function resolveFitWidthDimensions(metrics: IPdfPageMetric[], rawSize: number, page: TPageNumber, currentWidth: number) {
        if (!toValue(continuousScroll)) {
            return {
                availableSize: getFitAvailableSize(rawSize, 'width', page),
                baseDimension: currentWidth,
            };
        }
        return resolveSharedPdfFitWidthDimensions({
            metrics,
            rawSize,
            page,
            currentWidth,
            viewMode: toValue(viewMode),
            totalPages: toValue(numPages),
            continuousScroll: true,
            widthRows: getFitWidthRowWidths(metrics),
        });
    }

    function buildFitScaleSignature(options: {
        mode: TFitMode;
        rawSize: number;
        availableSize: number;
        baseDimension: number;
        scalePage: number;
        totalPages: number;
    }) {
        return [
            options.mode,
            toValue(continuousScroll) ? 1 : 0,
            toValue(viewMode),
            toValue(viewRotation),
            toValue(equalizePageWidths) ? 1 : 0,
            options.totalPages,
            options.scalePage,
            Math.round(options.rawSize),
            Math.round(options.availableSize),
            options.baseDimension.toFixed(3),
        ].join('|');
    }

    function clampFitScale(scale: number) {
        return clampPdfFitScale(scale);
    }

    function logMissingFitDimensions(
        container: HTMLElement | null,
        normalizedPageMetrics: IPdfPageMetric[],
        currentSpreadBaseWidth: number | null,
        documentBaseHeight: number | null,
    ) {
        BrowserLogger.diagnostic('pdf-nav', '[scale] skipped computeFitWidthScale: missing container/base dimensions', {
            hasContainer: Boolean(container),
            basePageWidth: toValue(basePageWidth),
            basePageHeight: toValue(basePageHeight),
            normalizedPageMetricsCount: normalizedPageMetrics.length,
            currentSpreadBaseWidth,
            documentBaseHeight,
        });
    }

    function computeFitWidthScale(container: HTMLElement | null, options?: IFitScalePageOptions) {
        const totalPages = toValue(numPages);
        const normalizedPageMetrics = getNormalizedPageMetrics();
        const scalePage = resolveFitScalePage(options);
        const height = resolveDocumentBaseMetric(normalizedPageMetrics, 'height');
        const width = resolveCurrentSpreadBaseWidth(normalizedPageMetrics, toValue(viewMode), totalPages, scalePage);

        if (!container || !width || !height) {
            logMissingFitDimensions(container, normalizedPageMetrics, width, height);
            return false;
        }

        const mode = toValue(fitMode);
        const rawSize = getFitRawSize(container, mode, scalePage);

        if (rawSize <= 0) {
            BrowserLogger.diagnostic('pdf-nav', `[scale] skipped computeFitWidthScale: rawSize<=0 mode=${mode}`, {
                rawSize,
                clientWidth: container.clientWidth,
                clientHeight: container.clientHeight,
            });
            return false;
        }

        const dimensions =
            mode === 'height'
                ? {
                      availableSize: getFitAvailableSize(rawSize, mode, scalePage),
                      baseDimension: resolveFitHeightBaseDimension(normalizedPageMetrics, height, scalePage),
                  }
                : resolveFitWidthDimensions(normalizedPageMetrics, rawSize, scalePage, width);
        const { availableSize, baseDimension } = dimensions;
        if (availableSize <= 0) {
            BrowserLogger.diagnostic('pdf-nav', `[scale] skipped computeFitWidthScale: availableSize<=0 mode=${mode}`, {
                rawSize,
                baseMargin: DOCUMENT_PAGE_GUTTER_PX,
                availableSize,
            });
            return false;
        }
        const isContinuousPerRowFitHeight = mode === 'height' && toValue(continuousScroll) && !toValue(equalizePageWidths);
        const isPageIndependentFit = toValue(continuousScroll) || (mode === 'height' && toValue(equalizePageWidths));
        const fitScaleSignature = buildFitScaleSignature({
            mode,
            rawSize,
            availableSize,
            baseDimension: isContinuousPerRowFitHeight ? 0 : baseDimension,
            scalePage: isPageIndependentFit ? 0 : scalePage,
            totalPages,
        });

        if (lastFitScaleSignature.value === fitScaleSignature) {
            BrowserLogger.diagnostic('pdf-nav', `[scale] skipped computeFitWidthScale: dimensions unchanged mode=${mode}`, {
                rawSize,
                availableSize,
                baseDimension,
                fitScaleSignature,
            });
            return false;
        }

        lastFitScaleSignature.value = fitScaleSignature;

        const newScale = clampFitScale(availableSize / baseDimension);
        const nextPerRowHeightTarget = isContinuousPerRowFitHeight ? availableSize : null;
        const targetChanged = perRowFitHeightTarget.value !== nextPerRowHeightTarget;
        perRowFitHeightTarget.value = nextPerRowHeightTarget;

        const currentScale = fitWidthScale.value;
        if (newScale === currentScale && !targetChanged) {
            BrowserLogger.diagnostic('pdf-nav', `[scale] skipped computeFitWidthScale: scale unchanged mode=${mode}`, {
                currentScale,
                newScale,
                availableSize,
                baseDimension,
                epsilon: 0,
            });
            return false;
        }

        BrowserLogger.diagnostic(
            'pdf-nav',
            `[scale] computeFitWidthScale mode=${mode} ${fitWidthScale.value.toFixed(4)}->${newScale.toFixed(4)}`,
            {
                rawSize,
                availableSize,
                baseDimension,
                basePageWidth: toValue(basePageWidth),
                basePageHeight: toValue(basePageHeight),
                currentSpreadBaseWidth: width,
                documentBaseHeight: height,
                zoom: toValue(zoom),
                viewMode: toValue(viewMode),
                numPages: totalPages,
                currentPage: toValue(currentPage),
                scalePage,
                fitScaleSignature,
                previousScale: fitWidthScale.value,
                nextScale: newScale,
            },
        );
        fitWidthScale.value = newScale;
        return true;
    }

    function isFitScaleCurrentForMode(container: HTMLElement | null, mode: TFitMode, options?: IFitScalePageOptions) {
        const totalPages = toValue(numPages);
        const normalizedPageMetrics = getNormalizedPageMetrics();
        const scalePage = resolveFitScalePage(options);
        const height = resolveDocumentBaseMetric(normalizedPageMetrics, 'height');
        const width = resolveCurrentSpreadBaseWidth(normalizedPageMetrics, toValue(viewMode), totalPages, scalePage);

        if (!container || !width || !height) {
            return false;
        }

        const rawSize = getFitRawSize(container, mode, scalePage);
        if (rawSize <= 0) {
            return false;
        }

        const dimensions =
            mode === 'height'
                ? {
                      availableSize: getFitAvailableSize(rawSize, mode, scalePage),
                      baseDimension: resolveFitHeightBaseDimension(normalizedPageMetrics, height, scalePage),
                  }
                : resolveFitWidthDimensions(normalizedPageMetrics, rawSize, scalePage, width);
        const { availableSize, baseDimension } = dimensions;
        if (availableSize <= 0) {
            return false;
        }

        if (mode === 'height' && toValue(continuousScroll) && !toValue(equalizePageWidths)) {
            return perRowFitHeightTarget.value !== null && Math.abs(perRowFitHeightTarget.value - availableSize) < 0.5;
        }

        const expectedScale = clampFitScale(availableSize / baseDimension);

        return expectedScale === fitWidthScale.value;
    }

    function isFitWidthScaleCurrent(container: HTMLElement | null, options?: IFitScalePageOptions) {
        return isFitScaleCurrentForMode(container, toValue(fitMode), options);
    }

    /** Explicit continuous width-fit scale for auto-snap (D6): never reads the remembered `fitMode`. */
    function resolveContinuousFitWidthScale(container: HTMLElement | null) {
        if (!toValue(continuousScroll) || !container) {
            return null;
        }
        const totalPages = toValue(numPages);
        const normalizedPageMetrics = getNormalizedPageMetrics();
        const scalePage = resolveFitScalePage();
        const height = resolveDocumentBaseMetric(normalizedPageMetrics, 'height');
        const width = resolveCurrentSpreadBaseWidth(normalizedPageMetrics, toValue(viewMode), totalPages, scalePage);
        if (!width || !height) {
            return null;
        }
        const rawSize = getFitRawSize(container, 'width');
        if (rawSize <= 0) {
            return null;
        }
        const { availableSize, baseDimension } = resolveFitWidthDimensions(normalizedPageMetrics, rawSize, scalePage, width);
        if (availableSize <= 0 || baseDimension <= 0) {
            return null;
        }
        return clampFitScale(availableSize / baseDimension);
    }

    function invalidateScaleCache() {
        lastFitScaleSignature.value = null;
    }

    function seedOpeningFitScale(scale: number, targetRowHeight?: number | null) {
        const seededTarget =
            typeof targetRowHeight === 'number' && Number.isFinite(targetRowHeight) && targetRowHeight > 0 ? targetRowHeight : null;
        if (seededTarget !== null && isPerRowFitHeight.value) {
            perRowFitHeightTarget.value = seededTarget;
        }
        if (!Number.isFinite(scale) || scale <= 0) {
            return seededTarget !== null;
        }
        const nextScale = clampFitScale(scale);
        invalidateScaleCache();
        if (Math.abs(nextScale - fitWidthScale.value) < 0.001) {
            return seededTarget !== null;
        }
        fitWidthScale.value = nextScale;
        return true;
    }

    function resetScale() {
        fitWidthScale.value = 1;
        perRowFitHeightTarget.value = null;
        invalidateScaleCache();
    }

    return {
        fitWidthScale,
        perRowFitHeightTarget,
        isPerRowFitHeight,
        effectiveScale,
        layoutScaleKey,
        containerStyle,
        scaledMargin,
        getScaleForPage,
        computeFitWidthScale,
        shouldReserveFitHeightHorizontalScrollbar,
        doesFitHeightSpreadFitWidth,
        isFitWidthScaleCurrent,
        resolveContinuousFitWidthScale,
        invalidateScaleCache,
        seedOpeningFitScale,
        resetScale,
    };
};
