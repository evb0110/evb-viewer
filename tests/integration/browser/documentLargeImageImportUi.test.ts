import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {mkdir, readFile, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {createCanvas} from '@napi-rs/canvas';
import {PDFDocument, rgb, type PDFPage} from 'pdf-lib';
import {describe, expect, it} from 'vitest';
import {encodeMultiPageTiffHeader} from '@pdf-core/tiffEncoding';
import {
    collectConsoleProblems,
    lifecycle,
    openPdfFromChooser,
    readDownloadBytes,
    settleActiveOpen,
    waitForOpenFileReady,
} from './documentLifecycleTestHelpers';

function createExifOrientation6Jpeg(width: number, height: number) {
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    context.fillStyle = '#c83232';
    context.fillRect(0, 0, width, height);
    const baseJpeg = canvas.toBuffer('image/jpeg');
    const exifOrientation6 = Buffer.from([
        0xff, 0xe1, 0x00, 0x22, 0x45, 0x78, 0x69, 0x66, 0x00, 0x00, 0x49, 0x49, 0x2a, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x12, 0x01,
        0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]);
    return Buffer.concat([baseJpeg.subarray(0, 2), exifOrientation6, baseJpeg.subarray(2)]);
}

function createTwoFrameRgbaTiff(frames: Array<{width: number; height: number; rgba: [number, number, number, number]}>) {
    const payloads = frames.map(({width, height, rgba}) => {
        const bytes = new Uint8Array(width * height * 4);
        for (let offset = 0; offset < bytes.length; offset += 4) {
            bytes.set(rgba, offset);
        }
        return bytes;
    });
    const {header, firstDataOffset, totalByteLength} = encodeMultiPageTiffHeader(
        frames.map((frame, index) => ({
            width: frame.width,
            height: frame.height,
            dataLength: payloads[index]!.byteLength,
            dpiX: 72,
            dpiY: 72,
        })),
    );
    const tiff = Buffer.alloc(totalByteLength);
    tiff.set(header, 0);
    let offset = firstDataOffset;
    for (const payload of payloads) {
        tiff.set(payload, offset);
        offset += payload.byteLength;
    }
    return tiff;
}

function effectivePageSize(page: PDFPage) {
    const {width, height} = page.getSize();
    const rotation = ((page.getRotation().angle % 360) + 360) % 360;
    return rotation === 90 || rotation === 270 ? {width: height, height: width} : {width, height};
}

describe('browser large image import', () => {
    it('exports a multi-page PDF to multi-page TIFF and combines it back to PDF', async () => {
        const pdf = await PDFDocument.create();
        const firstPage = pdf.addPage([200, 300]);
        firstPage.drawRectangle({
            x: 20,
            y: 40,
            width: 160,
            height: 220,
            color: rgb(0.85, 0.15, 0.15),
        });
        const secondPage = pdf.addPage([240, 180]);
        secondPage.drawRectangle({
            x: 20,
            y: 20,
            width: 200,
            height: 140,
            color: rgb(0.15, 0.35, 0.85),
        });
        const sourcePdf = Buffer.from(await pdf.save());

        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1440,
                height: 900,
            },
        });
        const consoleProblems = collectConsoleProblems(page);
        try {
            // Match browsers without a directory picker (such as Android Chrome) so multi-page TIFF downloads directly.
            await page.addInitScript(() => {
                Reflect.set(window, 'showDirectoryPicker', undefined);
            });
            await openPdfFromChooser(page, {
                name: 'roundtrip-source.pdf',
                mimeType: 'application/pdf',
                buffer: sourcePdf,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 30_000});
            await settleActiveOpen(page);

            await page
                .getByRole('button', {
                    name: 'Menu',
                    exact: true,
                })
                .click();
            await page.getByRole('menu').first().waitFor();
            await page.getByRole('menuitem', {name: /^Export$/u}).hover();
            await page.getByRole('menuitem', {name: /^Export Multi-page TIFF/u}).click();

            const tiffDownload = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Export TIFF',
                    exact: true,
                })
                .click();
            const tiffBytes = await readDownloadBytes(await tiffDownload);
            expect(tiffBytes.byteLength).toBeGreaterThan(64);

            await page
                .getByRole('button', {
                    name: 'Menu',
                    exact: true,
                })
                .click();
            await page.getByRole('menu').first().waitFor();
            await page.getByRole('menuitem', {name: /^Combine Files to PDF/u}).click();
            await page.locator('[data-combine-page]').waitFor({timeout: 15_000});

            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Choose Files',
                    exact: true,
                })
                .click();
            await (
                await chooser
            ).setFiles({
                name: 'roundtrip-source.tif',
                mimeType: 'image/tiff',
                buffer: Buffer.from(tiffBytes),
            });

            await page
                .getByRole('button', {
                    name: 'Combine 1 file',
                    exact: true,
                })
                .click();

            await page.waitForFunction(
                () =>
                    document.body.textContent?.includes('The files could not be combined.') ||
                    (document.querySelector('[data-combine-page]') === null &&
                        document.querySelectorAll('.page_container--rendered canvas').length >= 2),
                undefined,
                {timeout: 30_000},
            );
            expect(await page.locator('body').innerText()).not.toContain('The files could not be combined.');
            expect(await page.locator('[data-combine-page]').count()).toBe(0);
            await settleActiveOpen(page);

            const combinedDownload = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save',
                    exact: true,
                })
                .click();
            const combinedPdfBytes = await readDownloadBytes(await combinedDownload);
            expect(Buffer.compare(Buffer.from(combinedPdfBytes), sourcePdf)).not.toBe(0);
            const combinedPdf = await PDFDocument.load(combinedPdfBytes);
            expect(combinedPdf.getPageCount()).toBe(2);
            const pageSizes = combinedPdf.getPages().map((pdfPage) => effectivePageSize(pdfPage));
            expect(pageSizes[0]!.width).toBeLessThan(pageSizes[0]!.height);
            expect(pageSizes[1]!.width).toBeGreaterThan(pageSizes[1]!.height);
            expect(consoleProblems).toEqual([]);
        } finally {
            await page.context().close();
        }
    }, 120_000);

    it('combines an EXIF-rotated JPEG with a two-frame TIFF preserving order and JPEG orientation', async () => {
        const rotatedJpeg = createExifOrientation6Jpeg(180, 90);
        const twoFrameTiff = createTwoFrameRgbaTiff([
            {width: 140, height: 100, rgba: [40, 120, 210, 255]},
            {width: 100, height: 100, rgba: [30, 160, 80, 255]},
        ]);

        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1440,
                height: 900,
            },
        });
        const consoleProblems = collectConsoleProblems(page);
        // The combine worker loads the file-backed engine, which reads the stored images by range.
        const engineRequests: string[] = [];
        page.context().on('request', (request) => {
            if (new URL(request.url()).pathname.includes('/evb-pdf-image-combine')) {
                engineRequests.push(new URL(request.url()).pathname);
            }
        });
        try {
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);

            await page
                .getByRole('button', {
                    name: 'Menu',
                    exact: true,
                })
                .click();
            await page.getByRole('menu').first().waitFor();
            await page.getByRole('menuitem', {name: /^Combine Files to PDF/u}).click();
            await page.locator('[data-combine-page]').waitFor({timeout: 15_000});

            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Choose Files',
                    exact: true,
                })
                .click();
            await (
                await chooser
            ).setFiles([
                {
                    name: '01-rotated.jpg',
                    mimeType: 'image/jpeg',
                    buffer: rotatedJpeg,
                },
                {
                    name: '02-two-frames.tif',
                    mimeType: 'image/tiff',
                    buffer: twoFrameTiff,
                },
            ]);

            await page
                .getByRole('button', {
                    name: 'Combine 2 files',
                    exact: true,
                })
                .click();

            await page.waitForFunction(
                () =>
                    document.body.textContent?.includes('The files could not be combined.') ||
                    (document.querySelector('[data-combine-page]') === null &&
                        document.querySelectorAll('.page_container--rendered canvas').length >= 1),
                undefined,
                {timeout: 30_000},
            );
            expect(await page.locator('body').innerText()).not.toContain('The files could not be combined.');
            await settleActiveOpen(page);

            const combinedDownload = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save',
                    exact: true,
                })
                .click();
            const combinedPdfBytes = await readDownloadBytes(await combinedDownload);
            const combinedPdf = await PDFDocument.load(combinedPdfBytes);
            expect(combinedPdf.getPageCount()).toBe(3);

            const pageSizes = combinedPdf.getPages().map((pdfPage) => effectivePageSize(pdfPage));
            expect(pageSizes[0]!.width / pageSizes[0]!.height).toBeCloseTo(0.5, 2);
            expect(pageSizes[1]!.width / pageSizes[1]!.height).toBeCloseTo(1.4, 2);
            expect(pageSizes[2]!.width / pageSizes[2]!.height).toBeCloseTo(1.0, 2);
            expect(engineRequests).toContain(browserWasmPath('evb-pdf-image-combine-host.wasm'));
            expect(consoleProblems).toEqual([]);
        } finally {
            await page.context().close();
        }
    }, 120_000);

    it('opens and saves a scan whose encoded image and combined PDF exceed 16 MiB', async () => {
        const evidence = process.env.EVB_LARGE_IMAGE_EVIDENCE_DIR;
        if (evidence) {
            await mkdir(evidence, {recursive: true});
        }
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1440,
                height: 900,
            },
        });
        try {
            const scan = await readFile(join(process.cwd(), 'tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg'));
            // Valid JPEG comment segments increase encoded size without changing
            // the real scan's pixels or requiring an enormous decoded raster.
            const comment = Buffer.alloc(65537, 65);
            comment.set([255, 254, 255, 255]);
            const comments = Array.from({length: 270}, () => comment);
            const image = Buffer.concat([scan.subarray(0, 2), ...comments, scan.subarray(2)]);
            expect(image.byteLength).toBeGreaterThan(16 * 1024 * 1024);
            await openPdfFromChooser(page, {
                name: 'large-missale-scan.jpg',
                mimeType: 'image/jpeg',
                buffer: image,
            });
            await page.waitForFunction(
                () => document.querySelector('.page_container--rendered canvas') || document.body.textContent?.includes('16MB'),
                undefined,
                {timeout: 30000},
            );
            expect(await page.locator('.page_container--rendered canvas').count()).toBeGreaterThan(0);
            if (evidence) {
                await page.screenshot({path: join(evidence, 'opened.png')});
            }
            const download = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save',
                    exact: true,
                })
                .click();
            const saved = await readDownloadBytes(await download);
            expect(saved.byteLength).toBeGreaterThan(16 * 1024 * 1024);
            expect((await PDFDocument.load(saved)).getPageCount()).toBe(1);
            expect(saved.includes(image)).toBe(true);
        } finally {
            if (evidence) {
                await page.screenshot({path: join(evidence, 'terminal.png')});
            }
            if (evidence) {
                await writeFile(join(evidence, 'terminal.txt'), await page.locator('body').innerText());
            }
            await page.context().close();
        }
    }, 120000);
});
