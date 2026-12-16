export interface IPngResolution {
    x: number;
    y: number;
    unit: number;
}

export interface IDecodedPng {
    width: number;
    height: number;
    depth: number;
    channels: number;
    data: Uint8Array<ArrayBuffer> | Uint16Array<ArrayBuffer>;
    palette?: number[][];
    resolution?: IPngResolution;
    text: Record<string, string>;
}

export interface IEncodePngInput {
    width: number;
    height: number;
    data: Uint8Array | Uint16Array | Uint8ClampedArray | number[];
    channels?: number;
    depth?: number;
    palette?: number[][];
    resolution?: { x: number; y: number; unit?: number };
    text?: Record<string, string>;
}

export interface IEncodePngOptions {
    zlib?: { level?: number };
}

export interface IDecodePngOptions {
    checkCrc?: boolean;
}

export interface IDecodedTiffFrame {
    width: number;
    height: number;
    compression: number;
    samplesPerPixel: number;
    rowsPerStrip: number;
    resolutionUnit: number;
    predictor: number;
    xResolution: number | undefined;
    yResolution: number | undefined;
    stripOffsets: number[];
    stripByteCounts: number[];
    extraSamples: number[];
    rgba: Uint8Array<ArrayBuffer>;
}

export interface IEncodeTiffOptions {
    channels?: 1 | 3 | 4;
    dpiX?: number;
    dpiY?: number;
    resolutionUnit?: number;
}

export const RASTER_IO_REQUEST_VERSION: number;
export const RASTER_IO_REQUEST_HEADER_BYTES: number;
export const RASTER_IO_OP_DECODE_PNG: number;
export const RASTER_IO_OP_ENCODE_PNG: number;
export const RASTER_IO_OP_DECODE_TIFF: number;
export const RASTER_IO_OP_ENCODE_TIFF: number;

export function toRasterBytes(input: ArrayBufferView | ArrayBuffer): Uint8Array;
export function writeRasterIoRequest(
    op: number,
    reserved: number,
    width: number,
    height: number,
    payload: Uint8Array,
    target: Uint8Array,
): void;
export function parseDecodedPngResponse(raw: Uint8Array): IDecodedPng;
export function buildEncodePngRequest(image: IEncodePngInput, options?: IEncodePngOptions): { reserved: number; payload: Uint8Array };
export function parseDecodedTiffResponse(raw: Uint8Array): IDecodedTiffFrame[];
export function buildEncodeTiffPayload(pixels: ArrayBufferView | ArrayBuffer, options?: IEncodeTiffOptions): Uint8Array;
