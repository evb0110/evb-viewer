import type {RenderParameters} from 'pdfjs-dist/types/src/display/api';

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

export type TPdfPageRenderOptions = Omit<RenderParameters, 'viewport'> & {
    viewport: IPdfViewport;
};

export type TPdfTextBox = 'view' | 'media';

export interface IPdfTextContentOptions {
    includeMarkedContent?: boolean | undefined;
    disableNormalization?: boolean | undefined;
    textBox?: TPdfTextBox | undefined;
    applyActualText?: boolean | undefined;
    includeAnnotationText?: boolean | undefined;
}

export interface IPdfPage {
    readonly pageNumber: number;
    readonly rotate: number;
    readonly userUnit?: number;
    readonly view: readonly number[];
    readonly objs: Iterable<unknown>;
    getViewport(options: {scale: number; rotation?: number}): IPdfViewport;
    getTextContent(options?: IPdfTextContentOptions): Promise<IPdfTextContent>;
    streamTextContent(options?: IPdfTextContentOptions): ReadableStream<IPdfTextContentChunk>;
    getStructTree?(): Promise<unknown | null>;
    getAnnotations(options?: {intent?: string}): Promise<readonly IPdfAnnotation[]>;
    getOperatorList(options?: {annotationMode?: number}): Promise<IPdfOperatorList>;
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
    clone(options?: {scale?: number; rotation?: number}): IPdfViewport;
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
    // eslint-disable-next-line typescript/no-unsafe-function-type
    onContinue?: Function | undefined;
}

export interface IPdfTextContent {
    readonly items: Array<IPdfTextItem | IPdfMarkedContent>;
    readonly styles: Record<string, IPdfTextStyle>;
    readonly lang: string | null;
    readonly hasUnsupportedActualText?: boolean | undefined;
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
