import type {
    IDecodedPng,
    IDecodedTiffFrame,
    IDecodePngOptions,
    IEncodePngInput,
    IEncodePngOptions,
    IEncodeTiffOptions,
    IPngResolution,
} from '../../packages/contracts/rasterIoCodecFrames.mjs';

export type { IDecodedPng, IDecodedTiffFrame, IDecodePngOptions, IEncodePngInput, IEncodePngOptions, IEncodeTiffOptions, IPngResolution };

export function decodePng(bytes: ArrayBufferView | ArrayBuffer, options?: IDecodePngOptions): IDecodedPng;
export function encodePng(image: IEncodePngInput, options?: IEncodePngOptions): Uint8Array<ArrayBuffer>;
export function decodeTiff(bytes: ArrayBufferView | ArrayBuffer): IDecodedTiffFrame[];
export function encodeTiff(
    pixels: ArrayBufferView | ArrayBuffer,
    width: number,
    height: number,
    options?: IEncodeTiffOptions,
): Uint8Array<ArrayBuffer>;
