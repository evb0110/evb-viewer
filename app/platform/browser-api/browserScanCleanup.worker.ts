/// <reference lib="webworker" />

import { BrowserWasmIdentityError, createWasmIdentityObserver, type TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import { encode as encodePng } from 'fast-png';
import {
    getBrowserScanCleanupWorkerRequestId,
    parseBrowserScanCleanupWorkerRequest,
    type IBrowserScanCleanupWorkerProgressEvent,
    type IBrowserScanCleanupWorkerResultMap,
    type TBrowserScanCleanupWorkerRequest,
} from '@contracts/scan-cleanup/browserScanCleanupWorker';
import type { IScanCleanupWasmSubPageProgress } from '@contracts/scan-cleanup/browserScanCleanupWasm';
import { assembleBrowserPdfRasterPpm } from '@app/platform/browser-api/assembleBrowserPdfRasterPpm';
import {
    analyzeBrowserScanCleanupPage,
    planBrowserScanCleanupAnalysis,
    reduceBrowserScanCleanupInkPrior,
    renderBrowserScanCleanupPage,
    renderBrowserScanCleanupPreview,
    sampleBrowserScanCleanupInk,
} from '@app/platform/browser-api/browserScanCleanupWasm';
import { NativeWasmThreadStartError } from '@app/platform/browser/nativeWasmThreadedTool';
import { handlePrecompiledWasmModuleMessage } from '@app/platform/browser/loadWasmWithDeadline';
import { registerReadyBrowserRasterIoWasmModule, tryEncodeRgbPngFastWithReadyWasm } from '@app/platform/browser-api/browserRasterIoWasm';
import { SCAN_CLEANUP_THREADED_ENGINE_UNAVAILABLE } from '@app/platform/browser-api/scanCleanupEngineWorkerName';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import { parsePrecompiledWasmModuleMessage } from '@contracts/precompiledWasmModule';
import { getErrorMessage } from '@app/utils/error';

declare const self: DedicatedWorkerGlobalScope;

/** A binary PPM's size and pixels, as `createPpmRaster` and Poppler write it. */
function readPpm(ppm: Uint8Array) {
    const match = /^P6\s+(\d+)\s+(\d+)\s+255\s/u.exec(new TextDecoder().decode(ppm.subarray(0, 64)));
    if (!match) {
        throw new Error('Scan cleanup page raster is not a binary PPM');
    }
    const width = Number(match[1]);
    const height = Number(match[2]);
    const offset = match[0].length;
    if (ppm.byteLength - offset !== width * height * 3) {
        throw new Error('Scan cleanup page raster has a truncated PPM payload');
    }
    return {
        width,
        height,
        data: ppm.subarray(offset),
    };
}

// Every browser allocates a canvas of this size; larger ones are checked.
const UNIVERSAL_CANVAS_EDGE = 4096;

/**
 * The browser's own PNG encoder, about three times faster than level-1 JS on
 * a cold preview with the same RGB pixels. Null where this runtime has no
 * OffscreenCanvas or cannot allocate one this large.
 */
async function encodeRgbPngWithCanvas(width: number, height: number, rgb: Uint8Array) {
    if (typeof OffscreenCanvas === 'undefined') {
        return null;
    }
    const canvas = new OffscreenCanvas(width, height);
    try {
        const context = canvas.getContext('2d');
        if (!context) {
            return null;
        }
        const rgba = new Uint8ClampedArray(width * height * 4);
        for (let source = 0, target = 0; source < rgb.byteLength; source += 3, target += 4) {
            rgba[target] = rgb[source]!;
            rgba[target + 1] = rgb[source + 1]!;
            rgba[target + 2] = rgb[source + 2]!;
            rgba[target + 3] = 255;
        }
        context.putImageData(new ImageData(rgba, width, height), 0, 0);
        // A canvas past the browser's limit still constructs, but stays blank.
        if (
            (width > UNIVERSAL_CANVAS_EDGE || height > UNIVERSAL_CANVAS_EDGE) &&
            context.getImageData(width - 1, height - 1, 1, 1).data[3] !== 255
        ) {
            return null;
        }
        const blob = await canvas.convertToBlob({ type: 'image/png' });
        return new Uint8Array(await blob.arrayBuffer());
    } finally {
        canvas.width = canvas.height = 0;
    }
}

async function handle(
    request: TBrowserScanCleanupWorkerRequest,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IBrowserScanCleanupWorkerResultMap[TBrowserScanCleanupWorkerRequest['type']]> {
    const emitProgress = (progress: IScanCleanupWasmSubPageProgress) => {
        self.postMessage({
            id: request.id,
            type: 'progress',
            stage: progress.stage,
            completed: progress.completed,
            total: progress.total,
        } satisfies IBrowserScanCleanupWorkerProgressEvent);
    };
    switch (request.type) {
        case 'assemble-raster':
            return { ppm: toTransferableUint8Array(assembleBrowserPdfRasterPpm(request.payload.image)) };
        case 'encode-png': {
            const { width, height, data } = readPpm(request.payload.ppm);
            // Use the fast Rust/Wasm RGB PNG encoder synchronously only when it
            // is already compiled and ready; on cache miss, slow network, or
            // load failure, fall back immediately to the browser's encoder, or
            // level-1 JS without a canvas, so cold first draw never waits on
            // Wasm delivery.
            const wasmPng = tryEncodeRgbPngFastWithReadyWasm(width, height, data);
            if (wasmPng !== null) {
                return { png: wasmPng };
            }
            const canvasPng = await encodeRgbPngWithCanvas(width, height, data);
            if (canvasPng !== null) {
                return { png: canvasPng };
            }
            return {
                png: toTransferableUint8Array(
                    encodePng(
                        {
                            width,
                            height,
                            data,
                            channels: 3,
                            depth: 8,
                        },
                        { zlib: { level: 1 } },
                    ),
                ),
            };
        }
        case 'render-preview':
            return renderBrowserScanCleanupPreview(request.payload, emitProgress, observeIdentity);
        case 'render-page':
            return renderBrowserScanCleanupPage(request.payload, emitProgress, observeIdentity);
        case 'analyze-page':
            return analyzeBrowserScanCleanupPage(request.payload, emitProgress, observeIdentity);
        case 'plan-analysis':
            return planBrowserScanCleanupAnalysis(request.payload, observeIdentity);
        case 'sample-ink':
            return sampleBrowserScanCleanupInk(request.payload, observeIdentity);
        case 'reduce-ink-prior':
            return reduceBrowserScanCleanupInkPrior(request.payload, observeIdentity);
    }
}

/** Every buffer a result owns, so the reply moves them instead of copying. */
function transferablesOf(value: unknown, found = new Set<ArrayBuffer>()): Set<ArrayBuffer> {
    if (value instanceof Uint8Array) {
        if (value.buffer instanceof ArrayBuffer) {
            found.add(value.buffer);
        }
    } else if (Array.isArray(value)) {
        for (const entry of value) {
            transferablesOf(entry, found);
        }
    } else if (typeof value === 'object' && value !== null) {
        for (const entry of Object.values(value)) {
            transferablesOf(entry, found);
        }
    }
    return found;
}

self.addEventListener('message', async (event: MessageEvent<unknown>) => {
    const precompiled = parsePrecompiledWasmModuleMessage(event.data);
    if (precompiled !== null) {
        handlePrecompiledWasmModuleMessage(event.data);
        registerReadyBrowserRasterIoWasmModule(precompiled.path, precompiled.module);
        return;
    }
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
    const request = parseBrowserScanCleanupWorkerRequest(event.data);
    if (request === null) {
        const id = getBrowserScanCleanupWorkerRequestId(event.data);
        if (id !== null) {
            self.postMessage({
                id,
                ok: false,
                error: 'Invalid browser scan cleanup worker request',
            });
        }
        return;
    }
    try {
        const identity = createWasmIdentityObserver(
            request.requireEngineIdentity === true && request.type !== 'encode-png' && request.type !== 'assemble-raster',
        );
        const data = await handle(request, identity.observe);
        const engineSha256 = identity.finish(data);
        self.postMessage({ id: request.id, type: request.type, ok: true, data, ...(engineSha256 ? { engineSha256 } : {}) }, [
            ...transferablesOf(data),
        ]);
    } catch (error) {
        if (error instanceof NativeWasmThreadStartError) {
            // Nothing ran: the page gets its request back to run on today's engine.
            self.postMessage(
                {
                    id: request.id,
                    ok: false,
                    error: error.message,
                    errorEnvelope: {
                        code: SCAN_CLEANUP_THREADED_ENGINE_UNAVAILABLE,
                        message: error.message,
                        details: { payload: request.payload },
                    },
                },
                [...transferablesOf(request.payload)],
            );
            return;
        }
        self.postMessage({
            id: request.id,
            ok: false,
            error: getErrorMessage(error),
            ...(error instanceof BrowserWasmIdentityError ? { errorEnvelope: error.errorEnvelope } : {}),
        });
    }
});
