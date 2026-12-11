import {parsePageNumber} from '@contracts/pageNumbers';
import type {TPageNumber} from '@contracts/pageNumbers';

import type {IPdfPageMetric} from '@app/types/pdfUi';
import {
    buildPdfPageScaleStyle,
    createPdfPageScale,
    resolvePdfPagePixelGrid,
} from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';

const placeholderSizeCache = new WeakMap<
    HTMLElement,
    {
        width: number;
        height: number;
    }
>();

function setStyleProperty(style: CSSStyleDeclaration, property: string, value: string) {
    if (typeof style.setProperty === 'function') {
        style.setProperty(property, value);
        return;
    }

    // Some renderer unit tests intentionally use a minimal HTMLElement double.
    // Keep this pure geometry helper compatible with those doubles without
    // weakening the browser path, where CSSStyleDeclaration#setProperty exists.
    Reflect.set(style, property, value);
}

export function setupPagePlaceholderSizes(
    containerRoot: HTMLElement,
    pageMetrics: IPdfPageMetric[],
    scale: number,
    getScaleForPage: ((pageNumber: TPageNumber) => number) | undefined = undefined,
    getMetricForPage: ((pageNumber: TPageNumber) => IPdfPageMetric | undefined) | undefined = undefined,
    outputScale = 1,
) {
    const containers = containerRoot.querySelectorAll<HTMLDivElement>('.page_container');
    containers.forEach((container) => {
        const parsedPageNumber = Number.parseInt(container.dataset.page ?? '', 10);
        const pageNumber = parsePageNumber(parsedPageNumber);
        if (pageNumber === null) {
            return;
        }
        const metric = getMetricForPage?.(pageNumber) ?? pageMetrics[pageNumber - 1];
        if (!metric) {
            return;
        }

        const pageScale = getScaleForPage?.(pageNumber) ?? scale;
        const {cssWidth: width, cssHeight: height} = resolvePdfPagePixelGrid(
            metric.width * pageScale,
            metric.height * pageScale,
            outputScale,
        );
        const renderScale = pageScale * (metric.viewScale ?? 1);
        const scaleStyle = buildPdfPageScaleStyle(createPdfPageScale(renderScale, metric.userUnit, outputScale));
        Object.entries(scaleStyle).forEach(([property, value]) => {
            setStyleProperty(container.style, property, value);
        });
        const cached = placeholderSizeCache.get(container);
        if (cached && cached.width === width && cached.height === height) {
            return;
        }
        container.style.width = `${width}px`;
        container.style.height = `${height}px`;
        placeholderSizeCache.set(container, {
            width,
            height,
        });
    });
}

/** Applies canonical placeholder styles resolved by the virtualization view model. */
export function applyPagePlaceholderStyles(
    containerRoot: HTMLElement,
    getPlaceholderStyle: (pageNumber: TPageNumber) => Record<string, string> | null,
) {
    const containers = containerRoot.querySelectorAll<HTMLDivElement>('.page_container');
    containers.forEach((container) => {
        const parsedPageNumber = Number.parseInt(container.dataset.page ?? '', 10);
        const pageNumber = parsePageNumber(parsedPageNumber);
        if (pageNumber === null) {
            return;
        }
        const style = getPlaceholderStyle(pageNumber);
        if (!style) {
            return;
        }
        const width = Number.parseFloat(style.width ?? '');
        const height = Number.parseFloat(style.height ?? '');
        Object.entries(style).forEach(([property, value]) => {
            if (property !== 'width' && property !== 'height') {
                setStyleProperty(container.style, property, value);
            }
        });
        if (!Number.isFinite(width) || !Number.isFinite(height)) {
            return;
        }
        const cached = placeholderSizeCache.get(container);
        if (cached && cached.width === width && cached.height === height) {
            return;
        }
        container.style.width = style.width!;
        container.style.height = style.height!;
        placeholderSizeCache.set(container, {
            width,
            height,
        });
    });
}
