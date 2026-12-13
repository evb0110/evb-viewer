import type { TPdfRasterLayerPolicy, TPdfViewerAnnotation } from './schemas';

export interface IPdfDocumentMetadata {
    readonly title: string | null;
    readonly author: string | null;
    readonly subject: string | null;
    readonly keywords: string | null;
    readonly creator: string | null;
    readonly producer: string | null;
    readonly creationDate: string | null;
    readonly modDate: string | null;
    readonly pdfVersion: string;
    readonly isEncrypted: boolean;
}

export type TPdfOutlineDestinationKind = 'XYZ' | 'Fit' | 'FitH' | 'FitV' | 'FitR' | 'FitB' | 'FitBH' | 'FitBV';

export interface IPdfOutlineOriginalDestination {
    readonly kind: TPdfOutlineDestinationKind;
    readonly sourceTarget: number | IPdfRef;
    readonly coordinates: readonly (number | null)[];
}

export type TPdfOutlineNameValue =
    { readonly name: string } | { readonly literal: readonly number[] } | { readonly hex: readonly number[] };

export type TPdfOutlineActionValue =
    | null
    | boolean
    | number
    | { readonly real: number }
    | TPdfOutlineNameValue
    | { readonly dict: ReadonlyArray<readonly [string, unknown]> }
    | readonly unknown[];

export interface IPdfOutlineAction {
    readonly dict: ReadonlyArray<readonly [string, TPdfOutlineActionValue]>;
}

export interface IPdfOutlineItem {
    readonly title: string;
    readonly pageIndex: number | null;
    readonly pageYRatio?: number | null;
    readonly namedDest: string | null;
    readonly originalDestination?: IPdfOutlineOriginalDestination;
    readonly originalAction?: IPdfOutlineAction;
    readonly originalNamedDest?: TPdfOutlineNameValue;
    readonly bold: boolean;
    readonly italic: boolean;
    readonly color: string | null;
    readonly items: readonly IPdfOutlineItem[];
}

export type TPdfOutlineItem = IPdfOutlineItem;

/**
 * A PDF document session. `cleanup()` reclaims transient caches on an open
 * document while `loadingTask.destroy()` disposes the document, closes its
 * native session, and releases host resources (file descriptors or workers).
 */
export interface IPdfDocument {
    readonly destroyed?: boolean;
    readonly numPages: number;
    readonly loadingTask: IPdfLoadingTask;
    getPage(pageNumber: number): Promise<IPdfPage>;
    getPageLabels(): Promise<string[] | null>;
    getOutline(): Promise<readonly TPdfOutlineItem[] | null>;
    getMetadata(): Promise<IPdfDocumentMetadata>;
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

export type TAnnotationMode = (typeof AnnotationMode)[keyof typeof AnnotationMode];

export type TPdfMatrix = [number, number, number, number, number, number];

export type TPdfAppearanceEdit =
    | Readonly<{ action: 'retain' | 'delete'; id: string }>
    | Readonly<{ action: 'replace' | 'append'; id: string; appearanceIndex: number; appearanceDocument?: number }>;

export interface IPdfNativeAnnotationAppearance {
    readonly digest: string;
    readonly pdf: Uint8Array | readonly Uint8Array[] | null;
    readonly annotations: readonly TPdfAppearanceEdit[];
}

export interface IPdfRasterTarget {
    readonly width: number;
    readonly height: number;
    write(rgba: Uint8ClampedArray<ArrayBuffer>): Promise<void> | void;
}

export interface IPdfPageRenderOptions {
    canvas: HTMLCanvasElement | null;
    canvasContext?: CanvasRenderingContext2D | undefined;
    /** A single bounded raster tile sink for headless encoders, with no canvas readback. */
    rasterTarget?: IPdfRasterTarget | undefined;
    viewport: IPdfViewport;
    transform?: readonly number[] | undefined;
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

export interface IPdfRenderToRgbaOptions {
    readonly viewport: IPdfViewport;
    readonly width?: number | undefined;
    readonly height?: number | undefined;
    readonly transform?: readonly number[] | undefined;
    readonly intent?: 'display' | 'print' | undefined;
    readonly annotationMode?: number | undefined;
    readonly nativeAnnotationAppearance?: IPdfNativeAnnotationAppearance | null | undefined;
    readonly hiddenAnnotationIds?: ReadonlySet<string> | undefined;
    readonly layerPolicy?: TPdfRasterLayerPolicy | undefined;
    readonly box?: 'view' | 'media' | undefined;
    readonly opaque?: boolean | undefined;
    readonly signal?: AbortSignal | undefined;
}

export interface IPdfRgbaImage {
    readonly width: number;
    readonly height: number;
    readonly data: Uint8ClampedArray<ArrayBuffer>;
}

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

export interface IPdfPageViewportRawDims {
    readonly pageWidth: number;
    readonly pageHeight: number;
    readonly pageX: number;
    readonly pageY: number;
}

export interface IPdfPageViewportOptions {
    readonly viewBox: readonly number[];
    readonly userUnit?: number | undefined;
    readonly scale: number;
    readonly rotation: number;
    readonly offsetX?: number | undefined;
    readonly offsetY?: number | undefined;
    readonly dontFlip?: boolean | undefined;
}

export interface IPdfPageViewportCloneOptions {
    readonly scale?: number | undefined;
    readonly rotation?: number | undefined;
    readonly offsetX?: number | undefined;
    readonly offsetY?: number | undefined;
    readonly dontFlip?: boolean | undefined;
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
    clone(options?: IPdfPageViewportCloneOptions): IPdfViewport;
}

export interface IPdfPageViewport extends IPdfViewport {
    readonly rawDims: IPdfPageViewportRawDims;
    readonly transform: TPdfMatrix;
    convertToViewportPoint(x: number, y: number): [number, number];
    convertToPdfPoint(x: number, y: number): [number, number];
    clone(options?: IPdfPageViewportCloneOptions): IPdfPageViewport;
}

export interface IPdfAnnotation extends Partial<
    Omit<TPdfViewerAnnotation, 'id' | 'annotationType' | 'subtype' | 'hasAppearance' | 'hasOwnCanvas' | 'annotationFlags'>
> {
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

export interface IPdfTextItem {
    readonly str: string;
    readonly dir: string;
    readonly transform: readonly number[];
    readonly width: number;
    readonly height: number;
    readonly fontName?: string | undefined;
    readonly hasEOL: boolean;
    readonly actualText?: boolean | undefined;
    readonly spaceWidth?: number | undefined;
}

export interface IPdfMarkedContent {
    readonly type: string;
    readonly tag?: string | undefined;
    readonly id?: string | undefined;
}

export interface IPdfTextStyle {
    readonly fontFamily: string;
    readonly ascent?: number | undefined;
    readonly descent?: number | undefined;
    readonly vertical?: boolean | undefined;
    readonly charWidths?: Readonly<Record<string, number>> | undefined;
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

export interface IPdfPage {
    readonly pageNumber: number;
    readonly rotate: number;
    readonly userUnit?: number;
    readonly view: readonly number[];
    getViewport(options: { scale: number; rotation?: number }): IPdfPageViewport;
    getTextContent(options?: IPdfTextContentOptions): Promise<IPdfTextContent>;
    streamTextContent(options?: IPdfTextContentOptions): ReadableStream<IPdfTextContentChunk>;
    getStructTree(): Promise<unknown | null>;
    getAnnotations(options?: { intent?: string }): Promise<readonly IPdfAnnotation[]>;
    getSourceDpi(): Promise<number | undefined>;
    getStampImage(ref: IPdfRef, signal: AbortSignal): Promise<{ width: number; height: number; pixels: Uint8Array } | null>;
    render(options: TPdfPageRenderOptions): IPdfRenderTask;
    renderToRGBA(options: IPdfRenderToRgbaOptions): Promise<IPdfRgbaImage>;
    cleanup(): void;
}

/** Supported inputs for supplying compiled or raw WASM binaries. */
export type TWasmBinarySource = WebAssembly.Module | Uint8Array | ArrayBuffer | URL | string;

/** Asynchronous positional range source (HTTP Range, IPC range reader, etc.). */
export interface IPdfRangeSource {
    readonly length: number;
    readRange(offset: number, length: number, signal: AbortSignal): Promise<Uint8Array>;
    readonly maxRangeBytes?: number | undefined;
    /**
     * When WebAssembly JSPI is absent in the current runtime, opening a range
     * source throws `PdfRangeJspiUnavailableError` by default. Set this to `true`
     * to opt into bounded sequential materialization instead.
     */
    readonly allowMaterializeFallback?: boolean | undefined;
    readonly maxMaterializeBytes?: number | undefined;
}

/** Minimal dedicated Worker surface used by browser/custom worker hosts. */
export interface IPdfWorkerLike {
    postMessage(message: unknown, transfer?: Transferable[]): void;
    addEventListener(type: 'message', listener: (event: MessageEvent<unknown>) => void): void;
    addEventListener(type: 'error', listener: (event: ErrorEvent) => void): void;
    addEventListener(type: 'messageerror', listener: (event: MessageEvent<unknown>) => void): void;
    removeEventListener(type: 'message', listener: (event: MessageEvent<unknown>) => void): void;
    removeEventListener(type: 'error', listener: (event: ErrorEvent) => void): void;
    removeEventListener(type: 'messageerror', listener: (event: MessageEvent<unknown>) => void): void;
    terminate(): void;
}

export interface IOpenPdfDocumentBaseOptions {
    readonly readerWasm: TWasmBinarySource;
    readonly tileWasm: TWasmBinarySource;
    readonly password?: string | undefined;
    readonly signal?: AbortSignal | undefined;
    readonly workerFactory?: (() => IPdfWorkerLike) | undefined;
    readonly workerUrl?: string | URL | undefined;
    readonly wasmHighWaterBytes?: number | undefined;
}

export type TOpenPdfDocumentOptions =
    | (IOpenPdfDocumentBaseOptions & { readonly data: Uint8Array; readonly blob?: undefined; readonly range?: undefined })
    | (IOpenPdfDocumentBaseOptions & { readonly blob: Blob; readonly data?: undefined; readonly range?: undefined })
    | (IOpenPdfDocumentBaseOptions & { readonly range: IPdfRangeSource; readonly data?: undefined; readonly blob?: undefined });
