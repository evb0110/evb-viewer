import type { IDjvuCompactForegroundColor } from '@contracts/djvuConversionPolicy';

export type TDjvuRenderMode = 'color' | 'black' | 'mask' | 'background' | 'foreground';

export type TDjvuPixelFormat = 'rgba' | 'rgb' | 'pbm';

export type TDjvuRotationDegrees = 0 | 90 | 180 | 270;

export interface IDjvuDocFileEntry {
    id: string;
    name: string;
    title: string;
    type: 'page' | 'include' | 'thumbnail' | 'shared-anno';
    pageNumber: number | null;
    size: number;
}

export interface IDjvuDocInfo {
    pageCount: number;
    docType: 'single' | 'bundled' | 'indirect' | 'old-bundled' | 'old-indexed' | 'unknown';
    hasOutline: boolean;
    files: IDjvuDocFileEntry[];
}

export interface IDjvuPageInfo {
    width: number;
    height: number;
    rawWidth: number;
    rawHeight: number;
    dpi: number;
    rotation: TDjvuRotationDegrees;
    pageType: 'bitonal' | 'photo' | 'compound' | 'unknown';
}

export interface IDjvuPageLayerChunk {
    present: boolean;
    kind: string;
    bytes: number;
    width: number | null;
    height: number | null;
}

export interface IDjvuPageStructure {
    pageNumber: number;
    pageBytes: number;
    rotation: TDjvuRotationDegrees;
    info: {
        width: number;
        height: number;
        dpi: number;
    } | null;
    hasMask: boolean;
    maskBytes: number | null;
    background: IDjvuPageLayerChunk | null;
    foreground: IDjvuPageLayerChunk | null;
}

export interface IDjvuPageLayerSummary {
    width: number;
    height: number;
    dpi: number;
    rotation: TDjvuRotationDegrees;
    maskChunkBytes: number | null;
    hasBackground: boolean;
    backgroundWidth: number | null;
    backgroundHeight: number | null;
    foreground: IDjvuCompactForegroundColor | null;
}

export interface IDjvuRenderRect {
    x: number;
    y: number;
    width: number;
    height: number;
}

export interface IDjvuRenderPageOptions {
    mode?: TDjvuRenderMode;
    pixelFormat?: TDjvuPixelFormat;
    targetWidth?: number;
    targetHeight?: number;
    rect?: IDjvuRenderRect;
}

export interface IDjvuRenderedPage {
    width: number;
    height: number;
    present: boolean;
    format: TDjvuPixelFormat;
    bytes: Uint8Array;
}

export interface IDjvuScopedRenderedPage {
    width: number;
    height: number;
    present: boolean;
    format: TDjvuPixelFormat;
    /**
     * Pixels available to the synchronous consumer.
     * Valid ONLY synchronously inside the `renderPageScoped` callback; must not escape.
     */
    bytes: Uint8Array;
}

export interface IDjvuOutlineRawItem {
    title: string;
    url: string;
    children: IDjvuOutlineRawItem[];
}

export interface IDjvuTextRawZone {
    type: string;
    lineId: number;
    xmin: number;
    ymin: number;
    xmax: number;
    ymax: number;
    text: string;
}

export interface IDjvuPageTextRaw {
    text: string;
    pageWidth: number;
    pageHeight: number;
    zones: IDjvuTextRawZone[];
}

export interface IDjvuComponentDirectory {
    names: string[];
    flags: number[];
}

export interface IDjvuComponentRequest {
    index: number;
    name: string;
}
