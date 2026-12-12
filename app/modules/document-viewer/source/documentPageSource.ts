import type { TDocumentRef } from '@contracts/documentRef';
import type { IPdfSearchProgress, IPdfSearchResponse, IResolvedSearchMatchOptions, TSearchResultOffset } from '@contracts/search';

export type TDocumentPageSourceKind = 'pdf' | 'djvu';
export type TDocumentRenderPriority = 'navigation' | 'visible' | 'nearby' | 'thumbnail' | 'prefetch';

export interface IDocumentPageMetrics {
    /** Page width in document points (1/72 inch). */
    widthPoints: number;
    /** Page height in document points (1/72 inch). */
    heightPoints: number;
    rotation: 0 | 90 | 180 | 270;
}

export interface IDocumentRenderLease {
    readonly widthPx: number;
    readonly heightPx: number;
    readonly bytes: number;
    readonly surface: HTMLCanvasElement | string;
    /** True when memory pressure or runtime allocation fallback forced a smaller grant than the effective target width. */
    readonly downgraded?: boolean;
    onInvalidated?(listener: () => void): () => void;
    promotePriority?(priority: TDocumentRenderPriority): void;
    setPriority?(priority: TDocumentRenderPriority): void;
    release(): void;
}

export interface IDocumentPageRenderRequest {
    pageNumber: number;
    widthPx: number;
    priority: TDocumentRenderPriority;
    signal: AbortSignal;
}

export interface IDocumentTextProvider {
    getPageText(pageNumber: number, signal: AbortSignal): Promise<string>;
}

export interface IDocumentSearchRequest {
    resultOffset?: TSearchResultOffset;
    matchOptions: IResolvedSearchMatchOptions;
    onProgress?: ((progress: IPdfSearchProgress) => void) | undefined;
    query: string;
    requestId: string;
    signal: AbortSignal;
}

export interface IDocumentSearchProvider {
    search(request: IDocumentSearchRequest): Promise<IPdfSearchResponse>;
}

export interface IDocumentOutlineItem {
    title: string;
    pageNumber: number | null;
    children: IDocumentOutlineItem[];
}

export interface IDocumentOutlineProvider {
    getOutline(signal: AbortSignal): Promise<IDocumentOutlineItem[]>;
}

export interface IDocumentThumbnailProvider {
    renderThumbnail(request: IDocumentPageRenderRequest): Promise<IDocumentRenderLease>;
}

export interface IDocumentRasterProvider {
    renderRaster(request: IDocumentPageRenderRequest): Promise<IDocumentRenderLease>;
}

export interface IDocumentPageSource {
    readonly kind: TDocumentPageSourceKind;
    readonly documentRef: TDocumentRef;
    readonly pageCount: number;
    readonly textProvider?: IDocumentTextProvider | undefined;
    readonly searchProvider?: IDocumentSearchProvider | undefined;
    readonly outlineProvider?: IDocumentOutlineProvider | undefined;
    readonly thumbnailProvider?: IDocumentThumbnailProvider | undefined;
    readonly rasterProvider?: IDocumentRasterProvider | undefined;
    /**
     * Set by a projection that lists another source's pages in its own order:
     * the page of that source a position shows. A view keeps a page's pixels
     * across projections of one document by this identity.
     */
    readonly sourcePageAt?: ((position: number) => number) | undefined;
    /**
     * Backing source identity for a projection. Thumbnails are retained across
     * `sourcePageAt` remaps only when both projections share the same backing
     * source identity.
     */
    readonly sourceIdentity?: unknown;
    /**
     * Resolves the effective capped width (in device pixels) for a requested
     * width after applying native page geometry and host/graphics caps so
     * callers key reuse on effective size rather than uncapped zoom demand.
     */
    resolveEffectiveRenderWidthPx?(pageNumber: number, requestedWidthPx: number): number | null;
    getPageMetrics(pageNumber: number, signal?: AbortSignal): Promise<IDocumentPageMetrics>;
    renderPage(request: IDocumentPageRenderRequest): Promise<IDocumentRenderLease>;
    dispose(): void;
}

export interface IDocumentSourceCapabilities {
    readonly annotations: boolean;
    readonly directImageExport: boolean;
    readonly outline: boolean;
    readonly pageEdits: boolean;
    readonly search: boolean;
    readonly text: boolean;
}

export const PDF_SOURCE_CAPABILITIES = {
    annotations: true,
    directImageExport: true,
    outline: true,
    pageEdits: true,
    search: true,
    text: true,
} as const satisfies IDocumentSourceCapabilities;

export function assertDocumentPageNumber(pageNumber: number, pageCount: number) {
    if (!Number.isInteger(pageNumber) || pageNumber < 1 || pageNumber > pageCount) {
        throw new RangeError(`Document page ${pageNumber} is outside 1..${pageCount}`);
    }
}
