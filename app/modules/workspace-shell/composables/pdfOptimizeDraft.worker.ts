/// <reference lib="webworker" />
import '@app/platform/legacyBrowserBuiltins';
import type { IPdfOptimizeDraftEncodeRequest } from './pdfOptimizeDraftEncoder';
import { PDF_OPTIMIZE_PREVIEW_MAX_BYTES } from '@contracts/electronApiDocuments';

declare const self: DedicatedWorkerGlobalScope;

let source: OffscreenCanvas | undefined;
let sourceDpi = 0;

async function encode({ sample, options }: IPdfOptimizeDraftEncodeRequest) {
    if (sample) {
        const canvas = new OffscreenCanvas(sample.width, sample.height);
        const context = canvas.getContext('2d', { alpha: false });
        if (!context) {
            return null;
        }
        const bitmap = await createImageBitmap(new Blob([sample.png.slice()], { type: 'image/png' }));
        try {
            context.drawImage(bitmap, 0, 0);
        } finally {
            bitmap.close();
        }
        source = canvas;
        sourceDpi = sample.dpi;
    }
    if (!source) {
        return null;
    }
    const scale = Math.min(options.imageScale, options.maxDpi === null ? 1 : options.maxDpi / sourceDpi);
    const canvas = new OffscreenCanvas(Math.max(1, Math.round(source.width * scale)), Math.max(1, Math.round(source.height * scale)));
    const context = canvas.getContext('2d', { alpha: false });
    if (!context) {
        return null;
    }
    if (options.colorMode === 'grayscale') {
        context.filter = 'grayscale(1)';
    }
    context.drawImage(source, 0, 0, canvas.width, canvas.height);
    const jpeg = await canvas.convertToBlob({ type: 'image/jpeg', quality: options.jpegQuality / 100 });
    return jpeg.type === 'image/jpeg' && jpeg.size <= PDF_OPTIMIZE_PREVIEW_MAX_BYTES ? await jpeg.arrayBuffer() : null;
}

self.onmessage = (event: MessageEvent<IPdfOptimizeDraftEncodeRequest>) => {
    void encode(event.data).then(
        (jpeg) => {
            if (jpeg) {
                self.postMessage(new Uint8Array(jpeg), [jpeg]);
            } else {
                self.postMessage(null);
            }
        },
        () => self.postMessage(null),
    );
};
