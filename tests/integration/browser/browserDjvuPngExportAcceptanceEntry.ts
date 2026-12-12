// fallow-ignore-file unused-file -- bundled by browserDjvuPngExportAcceptance.test.ts for Chromium.

import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { createBrowserImageExportCapability } from '@app/platform/browser-api/createBrowserImageExportCapability';
import { createDjvuWorkerFromPath, getDjvuWorkerPageSizes } from '@app/platform/browser-api/createDjvuWorkerFromPath';
import { requirePageNumber } from '@contracts/pageNumbers';
import { requireRequestId } from '@contracts/shared';

async function stageDjvuFixture(fixturePath: string) {
    const response = await fetch(fixturePath);
    if (!response.ok) {
        throw new Error(`Failed to load browser DjVu fixture ${fixturePath}: ${response.status}`);
    }
    return browserDocumentStore.createStoredDocument('browser-djvu-png-export.djvu', new Uint8Array(await response.arrayBuffer()), {
        mimeType: 'image/vnd.djvu',
        kind: 'source',
        retention: 'transient',
        saveKind: 'generic',
    });
}

// Chunked so a multi-megabyte PNG stays under the argument limit of fromCharCode.
function encodeBase64(bytes: Uint8Array) {
    let binary = '';
    for (let offset = 0; offset < bytes.byteLength; offset += 0x8000) {
        binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    }
    return btoa(binary);
}

async function sha256Hex(bytes: Uint8Array<ArrayBuffer>) {
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
    return Array.from(digest, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

/** Runs the production one-page image export and times the whole user action. */
async function exportDjvuPageAsPng(fixturePath: string, pageNumber: number) {
    const sourcePath = await stageDjvuFixture(fixturePath);
    const directory = await navigator.storage.getDirectory();
    const name = `djvu-png-${crypto.randomUUID()}.png`;
    const handle = await directory.getFileHandle(name, { create: true });
    Reflect.set(window, 'showSaveFilePicker', async () => handle);
    try {
        const started = performance.now();
        const result = await createBrowserImageExportCapability().exportPdfToImages(
            sourcePath,
            [requirePageNumber(pageNumber)],
            requireRequestId(`browser-djvu-png-export-${name}`),
            'djvu',
        );
        const actionMs = performance.now() - started;
        const bytes = new Uint8Array(await (await handle.getFile()).arrayBuffer());
        if (!result.success || bytes.byteLength === 0) {
            throw new Error(`Browser DjVu PNG export of ${fixturePath} page ${pageNumber} did not write a file`);
        }
        return {
            actionMs,
            bytesBase64: encodeBase64(bytes),
        };
    } finally {
        Reflect.deleteProperty(window, 'showSaveFilePicker');
        await directory.removeEntry(name).catch(() => undefined);
        await browserDocumentStore.remove(sourcePath);
    }
}

/** The DjVuLibre RGBA render the Canvas path uploads, reduced to an RGB digest and an alpha census. */
async function readDjvuReferencePixels(fixturePath: string, pageNumber: number) {
    const sourcePath = await stageDjvuFixture(fixturePath);
    const worker = await createDjvuWorkerFromPath(sourcePath);
    try {
        const pageSize = (await getDjvuWorkerPageSizes(worker))[pageNumber - 1]!;
        const rendered = await worker.renderPage(pageNumber, { mode: 'color', pixelFormat: 'rgba' });
        const pixelCount = rendered.width * rendered.height;
        const rgb = new Uint8Array(pixelCount * 3);
        let nonOpaquePixels = 0;
        for (let pixel = 0; pixel < pixelCount; pixel += 1) {
            rgb[pixel * 3] = rendered.bytes[pixel * 4]!;
            rgb[pixel * 3 + 1] = rendered.bytes[pixel * 4 + 1]!;
            rgb[pixel * 3 + 2] = rendered.bytes[pixel * 4 + 2]!;
            if (rendered.bytes[pixel * 4 + 3] !== 255) {
                nonOpaquePixels += 1;
            }
        }
        return {
            width: rendered.width,
            height: rendered.height,
            dpi: pageSize.dpi,
            nonOpaquePixels,
            rgbSha256: await sha256Hex(rgb),
        };
    } finally {
        worker.terminate();
        await browserDocumentStore.remove(sourcePath);
    }
}

Reflect.set(globalThis, '__evbExportDjvuPageAsPng', exportDjvuPageAsPng);
Reflect.set(globalThis, '__evbReadDjvuReferencePixels', readDjvuReferencePixels);
