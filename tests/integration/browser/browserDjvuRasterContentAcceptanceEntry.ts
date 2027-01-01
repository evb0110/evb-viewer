// fallow-ignore-file unused-file -- bundled by browserDjvuRasterContentAcceptance.test.ts for Chromium.

import { PDFDict, PDFDocument, PDFName, PDFRawStream } from 'pdf-lib';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { runBrowserDjvuConversion, withBrowserDjvuWorker } from '@app/platform/browser-api/browserDjvuConversion';
import { requireJobId } from '@contracts/shared';
import { stageDjvuFixture } from './acceptanceHelpers';

function countInkPixels(pixels: Uint8ClampedArray) {
    let count = 0;
    for (let offset = 0; offset < pixels.length; offset += 4) {
        if (pixels[offset]! < 200 || pixels[offset + 1]! < 200 || pixels[offset + 2]! < 200) {
            count += 1;
        }
    }
    return count;
}

async function readSavedScanPixels(bytes: Uint8Array) {
    const pdf = await PDFDocument.load(bytes);
    const counts: Array<number | null> = [];
    for (const page of pdf.getPages()) {
        const images = page.node.Resources()?.lookup(PDFName.of('XObject'), PDFDict);
        if (!images) {
            throw new Error('Exported scan page has no image');
        }
        const image = images
            .values()
            .map((value) => pdf.context.lookup(value))
            .find((value) => value instanceof PDFRawStream && value.dict.get(PDFName.of('Subtype')) === PDFName.of('Image'));
        if (!(image instanceof PDFRawStream)) {
            throw new Error('Exported scan page has no image');
        }
        // A page kept as its JB2 mask is a bilevel image mask; the test
        // renders that page, as the browser cannot decode its JBIG2 here.
        if (image.dict.get(PDFName.of('ImageMask'))?.toString() === 'true') {
            counts.push(null);
            continue;
        }
        if (image.dict.get(PDFName.of('Filter')) !== PDFName.of('DCTDecode')) {
            throw new Error('Compact scan page has no decodable JPEG image');
        }
        const bitmap = await createImageBitmap(new Blob([new Uint8Array(image.getContents()).buffer], { type: 'image/jpeg' }));
        try {
            const canvas = document.createElement('canvas');
            canvas.width = bitmap.width;
            canvas.height = bitmap.height;
            const context = canvas.getContext('2d');
            if (!context) {
                throw new Error('Scan pixel canvas is unavailable');
            }
            context.drawImage(bitmap, 0, 0);
            counts.push(countInkPixels(context.getImageData(0, 0, canvas.width, canvas.height).data));
            document.body.append(canvas);
        } finally {
            bitmap.close();
        }
    }
    return counts;
}

async function installBrowserDjvuRasterContentAcceptance() {
    const source = await stageDjvuFixture('/fixtures/bitonal-faint-pencil.djvu', 'scan.djvu');
    const output = await browserDocumentStore.createStoredDocument('scan.pdf', new Uint8Array(), {
        kind: 'working',
        retention: 'transient',
        mimeType: 'application/pdf',
        saveKind: 'pdf',
    });
    const sourceInkPixels = await withBrowserDjvuWorker(
        source,
        async (worker) => {
            const counts: number[] = [];
            for (const page of [1, 2]) {
                const decoded = await worker.renderPage(page, { pixelFormat: 'rgba' });
                counts.push(
                    countInkPixels(new Uint8ClampedArray(decoded.bytes.buffer, decoded.bytes.byteOffset, decoded.bytes.byteLength)),
                );
            }
            return counts;
        },
        'convert',
    );
    document.body.innerHTML = '<button>Export compact PDF</button>';
    document.querySelector('button')!.addEventListener('click', (event) => {
        if (!event.isTrusted) {
            throw new Error('Scan export requires trusted input');
        }
        void (async () => {
            try {
                const result = await runBrowserDjvuConversion(source, output, {
                    jobId: requireJobId('browser-djvu-raster-content'),
                    pdfStrategy: 'compact-djvu-aware',
                    preserveBookmarks: false,
                });
                if (!result.success || !result.pdfPath) {
                    throw new Error(`Compact export failed: ${result.error ?? 'no PDF'}`);
                }
                const outputPdf = await browserDocumentStore.read(result.pdfPath);
                Reflect.set(globalThis, '__evbDjvuRasterContentResult', {
                    sourceInkPixels,
                    outputInkPixels: await readSavedScanPixels(outputPdf),
                    outputPdf: Array.from(outputPdf),
                    success: result.success,
                });
            } catch (error) {
                Reflect.set(globalThis, '__evbDjvuRasterContentResult', { error: String(error) });
            } finally {
                await browserDocumentStore.remove(output);
                await browserDocumentStore.remove(source);
            }
        })();
    });
}

Reflect.set(globalThis, '__evbInstallDjvuRasterContentAcceptance', installBrowserDjvuRasterContentAcceptance);
