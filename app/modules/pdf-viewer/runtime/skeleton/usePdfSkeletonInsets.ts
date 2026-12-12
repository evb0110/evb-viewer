import type { ComputedRef, InjectionKey, MaybeRefOrGetter } from 'vue';
import { requirePageIndex, type TPageNumber } from '@contracts/pageNumbers';
import type { IContentInsets } from '@app/types/pdfUi';
import { getLayoutPageHeight, getLayoutPageWidth, type IPdfPageLayoutMetrics } from '@app/modules/document-viewer/public';
import { clamp } from 'es-toolkit/math';

interface IPdfSkeletonContext {
    scaledSkeletonPadding: ComputedRef<IContentInsets | null>;
    scaledPageHeight: ComputedRef<number | null>;
    resolvePageSkeletonMetrics: (pageNumber: TPageNumber) => {
        padding: IContentInsets;
        height: number;
    } | null;
}

const pdfSkeletonContextKey: InjectionKey<IPdfSkeletonContext> = Symbol('PdfSkeletonContext');

function buildFallbackInsets(width: number, height: number): IContentInsets {
    const horizontal = clamp(width * 0.08, 8, width / 3);
    const vertical = clamp(height * 0.1, 10, height / 3);

    return {
        top: vertical,
        right: horizontal,
        bottom: vertical,
        left: horizontal,
    };
}

export const usePdfSkeletonContext = () => {
    const context = inject(pdfSkeletonContextKey);
    if (!context) {
        throw new Error('usePdfSkeletonContext must be used within a component that calls usePdfSkeletonInsets');
    }
    return context;
};

export const usePdfSkeletonInsets = (
    basePageWidth: MaybeRefOrGetter<number | null>,
    basePageHeight: MaybeRefOrGetter<number | null>,
    effectiveScale: MaybeRefOrGetter<number>,
    getPageLayout?: () => IPdfPageLayoutMetrics | null,
) => {
    const skeletonContentInsets = computed<IContentInsets | null>(() => {
        const width = toValue(basePageWidth);
        const height = toValue(basePageHeight);
        if (!width || !height) {
            return null;
        }
        return buildFallbackInsets(width, height);
    });

    const scaledSkeletonPadding = computed<IContentInsets | null>(() => {
        const insets = skeletonContentInsets.value;
        if (!insets) {
            return null;
        }
        const scale = toValue(effectiveScale);

        return {
            top: insets.top * scale,
            right: insets.right * scale,
            bottom: insets.bottom * scale,
            left: insets.left * scale,
        };
    });

    const scaledPageHeight = computed(() => {
        const height = toValue(basePageHeight);
        if (!height) {
            return null;
        }
        return Math.floor(height * toValue(effectiveScale));
    });

    function resolvePageSkeletonMetrics(pageNumber: TPageNumber) {
        const layout = getPageLayout?.();
        if (!layout || pageNumber < 1 || pageNumber > layout.base.totalPages) {
            return null;
        }
        const pageIndex = requirePageIndex(pageNumber - 1, layout.base.totalPages);
        const width = getLayoutPageWidth(layout, pageIndex);
        const height = getLayoutPageHeight(layout, pageIndex);
        if (!Number.isFinite(width) || width <= 0 || !Number.isFinite(height) || height <= 0) {
            return null;
        }
        return {
            padding: buildFallbackInsets(width, height),
            height: Math.floor(height),
        };
    }

    provide(pdfSkeletonContextKey, {
        scaledSkeletonPadding,
        scaledPageHeight,
        resolvePageSkeletonMetrics,
    });

    // Insets derive purely from admitted page dimensions; kept as a no-op for viewport reset callers.
    function resetInsets() {}

    return {
        skeletonContentInsets,
        scaledSkeletonPadding,
        scaledPageHeight,
        resolvePageSkeletonMetrics,
        resetInsets,
    };
};
