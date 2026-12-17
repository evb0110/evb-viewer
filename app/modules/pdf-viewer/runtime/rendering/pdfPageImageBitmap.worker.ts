/// <reference lib="webworker" />

import '@app/platform/legacyBrowserBuiltins';

export type TPdfStencilTintMode = 'none' | 'black';

export interface IPdfPageImageBitmapWorkerRequest {
    readonly id: number;
    readonly buffer: ArrayBuffer;
    readonly byteOffset: number;
    readonly byteLength: number;
    readonly width: number;
    readonly height: number;
    readonly tintMode: TPdfStencilTintMode;
}

export interface IPdfPageImageBitmapWorkerResponse {
    readonly id: number;
    readonly bitmap?: ImageBitmap | undefined;
    readonly error?: string | undefined;
}

declare const self: DedicatedWorkerGlobalScope;

const isLittleEndian = new Uint8Array(new Uint32Array([0x01020304]).buffer)[0] === 0x04;

function zeroRgbPreserveAlpha(rgba: Uint8ClampedArray) {
    if (isLittleEndian && (rgba.byteOffset & 3) === 0 && (rgba.byteLength & 3) === 0) {
        const words = new Uint32Array(rgba.buffer, rgba.byteOffset, rgba.byteLength >>> 2);
        for (let index = 0; index < words.length; index += 1) {
            words[index]! &= 0xff000000;
        }
        return;
    }
    for (let index = 0; index < rgba.length; index += 4) {
        rgba[index] = 0;
        rgba[index + 1] = 0;
        rgba[index + 2] = 0;
    }
}

async function decode(request: IPdfPageImageBitmapWorkerRequest): Promise<IPdfPageImageBitmapWorkerResponse> {
    const rgba = new Uint8ClampedArray(request.buffer, request.byteOffset, request.byteLength);
    if (request.tintMode === 'black') {
        zeroRgbPreserveAlpha(rgba);
    }
    const bitmap = await createImageBitmap(new ImageData(rgba, request.width, request.height));
    return {
        id: request.id,
        bitmap,
    };
}

self.onmessage = (event: MessageEvent<IPdfPageImageBitmapWorkerRequest>) => {
    const request = event.data;
    void decode(request).then(
        (response) => {
            if (response.bitmap) {
                self.postMessage(response, [response.bitmap]);
            } else {
                self.postMessage(response);
            }
        },
        (error: unknown) => {
            const message = error instanceof Error ? error.message : String(error);
            self.postMessage({ id: request.id, error: message } satisfies IPdfPageImageBitmapWorkerResponse);
        },
    );
};
