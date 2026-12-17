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

export function decodePng(bytes: ArrayBufferView | ArrayBuffer, options?: IDecodePngOptions): IDecodedPng;
export function encodePng(image: IEncodePngInput, options?: IEncodePngOptions): Uint8Array<ArrayBuffer>;
export function decodeTiff(bytes: ArrayBufferView | ArrayBuffer): IDecodedTiffFrame[];
export function encodeTiff(
    pixels: ArrayBufferView | ArrayBuffer,
    width: number,
    height: number,
    options?: IEncodeTiffOptions,
): Uint8Array<ArrayBuffer>;
