import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type { TPdfRasterLayerPolicy } from '@contracts/pdfRasterJob';

/**
 * A PDF document session. Its two lifecycle operations are separate:
 * `cleanup` reclaims caches of a document that stays open and may be used
 * again, and destroying `loadingTask` disposes the document and its worker.
 * The loading task is the only disposal handle, so a caller cannot dispose a
 * document by cleaning its caches.
 */
export interface IPdfDocument {
    readonly destroyed?: boolean;
    readonly numPages: number;
    readonly loadingTask: IPdfLoadingTask;
    getPage(pageNumber: number): Promise<IPdfPage>;
    getPageLabels(): Promise<string[] | null>;
    getPageLabelRanges?(): Promise<IPdfPageLabelRange[] | null>;
    getDestination(destination: string): Promise<unknown[] | null>;
    getPageIndex(pageRef: IPdfRef): Promise<number>;
    cleanup(): Promise<void>;
}

export interface IPdfLoadingTask {
    destroy(): Promise<void>;
}

export interface IPdfRef {
    readonly num: number;
    readonly gen: number;
}

export const AnnotationMode = {
    DISABLE: 0,
    ENABLE: 1,
    ENABLE_FORMS: 2,
    ENABLE_STORAGE: 3,
} as const;

export type TPdfAppearanceEdit =
    | Readonly<{ action: 'retain' | 'delete'; id: string }>
    | Readonly<{ action: 'replace' | 'append'; id: string; appearanceIndex: number; appearanceDocument?: number }>;

/** Immutable writer output. Replacements keep their original annotation slots. */
export interface IPdfNativeAnnotationAppearance {
    readonly digest: string;
    readonly pdf: Uint8Array | readonly Uint8Array[] | null;
    readonly annotations: readonly TPdfAppearanceEdit[];
}

export interface IPdfPageRenderOptions {
    canvas: HTMLCanvasElement | null;
    canvasContext?: CanvasRenderingContext2D | undefined;
    /** A single bounded raster tile for an encoder, with no canvas readback. */
    rasterTarget?: {
        width: number;
        height: number;
        write: (rgba: Uint8ClampedArray<ArrayBuffer>) => Promise<void> | void;
    };
    viewport: IPdfViewport;
    transform?: number[] | undefined;
    intent?: 'display' | 'print' | undefined;
    annotationMode?: number | undefined;
    annotationCanvasMap?: Map<string, HTMLCanvasElement> | undefined;
    nativeAnnotationAppearance?: IPdfNativeAnnotationAppearance | null | undefined;
    hiddenAnnotationIds?: ReadonlySet<string> | undefined;
    background?: string | undefined;
    useRequestAnimationFrame?: boolean | undefined;
    layerPolicy?: TPdfRasterLayerPolicy | undefined;
    box?: 'view' | 'media' | undefined;
}

export type TPdfPageRenderOptions = IPdfPageRenderOptions;

export type TPdfTextBox = 'view' | 'media';

export interface IPdfTextContentOptions {
    includeMarkedContent?: boolean | undefined;
    omitUnmappedText?: boolean | undefined;
    disableNormalization?: boolean | undefined;
    textBox?: TPdfTextBox | undefined;
    applyActualText?: boolean | undefined;
    includeAnnotationText?: boolean | undefined;
    includeCharMetrics?: boolean | undefined;
}

export interface IPdfPage {
    readonly pageNumber: number;
    /** A large indexed Contents span is a paint-cost hint, never a byte limit. */
    readonly largeContentSpan?: boolean | undefined;
    readonly hasAnnotations?: boolean | undefined;
    readonly rotate: number;
    readonly userUnit?: number;
    readonly view: readonly number[];
    getViewport(options: { scale: number; rotation?: number }): IPdfViewport;
    getTextContent(options?: IPdfTextContentOptions): Promise<IPdfTextContent>;
    streamTextContent(options?: IPdfTextContentOptions): ReadableStream<IPdfTextContentChunk>;
    getStructTree?(): Promise<unknown | null>;
    getAnnotations(options?: { intent?: string }): Promise<readonly IPdfAnnotation[]>;
    getSourceDpi(): Promise<number | undefined>;
    getStampImage(ref: IPdfRef, signal: AbortSignal): Promise<{ width: number; height: number; pixels: Uint8Array } | null>;
    render(options: TPdfPageRenderOptions): IPdfRenderTask;
    cleanup(): void;
}

export interface IPdfViewport {
    readonly viewBox: number[];
    readonly userUnit: number;
    readonly scale: number;
    readonly rotation: number;
    readonly offsetX: number;
    readonly offsetY: number;
    readonly dontFlip?: boolean;
    readonly width: number;
    readonly height: number;
    readonly rawDims: object;
    readonly transform: number[];
    convertToViewportPoint(x: number, y: number): number[];
    convertToPdfPoint(x: number, y: number): number[];
    clone(options?: { scale?: number; rotation?: number }): IPdfViewport;
}

export interface IPdfAnnotation {
    readonly id?: string;
    readonly annotationType?: number;
    readonly subtype?: string;
    readonly hasAppearance?: boolean;
    readonly hasOwnCanvas?: boolean;
    readonly annotationFlags?: number;
}

export interface IPdfRenderTask {
    readonly imageCoordinates?: unknown;
    readonly onError?: unknown;
    readonly separateAnnots?: unknown;
    readonly promise: Promise<unknown>;
    cancel(extraDelay?: number): void;
    onContinue?: ((resume: () => void) => void) | undefined;
}

export interface IPdfTextContent {
    readonly items: Array<IPdfTextItem | IPdfMarkedContent>;
    readonly styles: Record<string, IPdfTextStyle>;
    readonly lang: string | null;
    readonly hasUnsupportedActualText?: boolean | undefined;
    readonly hasUnmappedText?: boolean | undefined;
}

export interface IPdfTextContentChunk extends IPdfTextContent {
    readonly last?: boolean | undefined;
}

export interface IPdfTextItem {
    readonly str: string;
    readonly dir: string;
    readonly transform: readonly number[];
    readonly width: number;
    readonly height: number;
    readonly fontName?: string;
    readonly hasEOL: boolean;
    readonly actualText?: boolean | undefined;
    readonly spaceWidth?: number | undefined;
}

export interface IPdfMarkedContent {
    readonly type: string;
    readonly id?: string;
}

export interface IPdfTextStyle {
    readonly fontFamily: string;
    readonly ascent?: number;
    readonly descent?: number;
    readonly vertical?: boolean;
    readonly charWidths?: Readonly<Record<string, number>> | undefined;
}

export interface IPdfOperatorList {
    readonly fnArray: number[];
    readonly argsArray: unknown[][];
}

export interface IPdfDocumentPageLease {
    readonly page: IPdfPage;
    release: () => void;
}
export type TPdfDocumentPageLeaseRetention = 'render-cache' | 'transient-background' | 'transient-render';
