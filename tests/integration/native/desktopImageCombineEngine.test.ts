import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createCanvas } from '@napi-rs/canvas';
import { encodePng } from '@scripts/lib/raster-io-codec.mjs';
import { compileWasmBinary, openDocument } from 'evb-pdf-rs';
import { PDFArray, PDFDict, PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts, rgb } from 'pdf-lib';
import * as v from 'valibot';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { shutdownDesktopEngine, runDesktopEngine } from '@electron/engine';
import { createPdfFileFromInputPaths, type ICreatePdfFromInputPathsProgress } from '@electron/image/pdfConversion';
import { resolveNativeExecutable } from '@electron/native-tools/resolveNativeToolsBase';
import { encodeMultiPageTiffHeader } from '@pdf-core/tiffEncoding';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import golden from '../../../native/protocol-fixtures/images-to-pdf.json';

const REPO_ROOT = resolve(import.meta.dirname, '../../..');
const READER_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-reader.wasm');
const TILE_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-tile.wasm');

const PAGE_GEOMETRY_SCHEMA = v.object({
    mediaBox: v.object({ width: v.number(), height: v.number() }),
    cropBox: v.nullable(v.object({ width: v.number(), height: v.number() })),
});

function sha256(bytes: Uint8Array): string {
    return createHash('sha256').update(bytes).digest('hex');
}

function checkWithExternalQpdf(filePath: string) {
    const probe = spawnSync('qpdf', ['--version'], { stdio: 'ignore' });
    if (probe.error !== undefined || probe.status !== 0) {
        return;
    }
    const check = spawnSync('qpdf', ['--check', filePath], { encoding: 'utf8' });
    expect(check.status, check.stderr + check.stdout).toBe(0);
}

function readExternalPdfInfo(filePath: string): Record<string, string> | null {
    const probe = spawnSync('pdfinfo', ['-v'], { stdio: 'ignore' });
    if (probe.error !== undefined || probe.status !== 0) {
        return null;
    }
    const result = spawnSync('pdfinfo', [filePath], { encoding: 'utf8' });
    expect(result.status, result.stderr + result.stdout).toBe(0);
    const info: Record<string, string> = {};
    for (const line of result.stdout.split(/\r?\n/u)) {
        const colon = line.indexOf(':');
        if (colon > 0) {
            info[line.slice(0, colon).trim()] = line.slice(colon + 1).trim();
        }
    }
    return info;
}

function createPgmBytes(width: number, height: number, value: number): Uint8Array {
    const header = Buffer.from(`P5\n${width} ${height}\n255\n`, 'ascii');
    const body = Buffer.alloc(width * height, value);
    return new Uint8Array(Buffer.concat([header, body]));
}

function createPpmBytes(width: number, height: number, r: number, g: number, b: number): Uint8Array {
    const header = Buffer.from(`P6\n${width} ${height}\n255\n`, 'ascii');
    const body = Buffer.alloc(width * height * 3);
    for (let i = 0; i < width * height; i += 1) {
        body[i * 3] = r;
        body[i * 3 + 1] = g;
        body[i * 3 + 2] = b;
    }
    return new Uint8Array(Buffer.concat([header, body]));
}

function create24BitBmpBytes(width: number, height: number, r: number, g: number, b: number): Uint8Array {
    const rowStride = Math.ceil((width * 3) / 4) * 4;
    const pixelBytes = rowStride * height;
    const fileSize = 54 + pixelBytes;
    const buf = Buffer.alloc(fileSize);
    buf.write('BM', 0, 'ascii');
    buf.writeUInt32LE(fileSize, 2);
    buf.writeUInt32LE(54, 10);
    buf.writeUInt32LE(40, 14);
    buf.writeInt32LE(width, 18);
    buf.writeInt32LE(height, 22);
    buf.writeUInt16LE(1, 26);
    buf.writeUInt16LE(24, 28);
    buf.writeUInt32LE(pixelBytes, 34);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            const offset = 54 + y * rowStride + x * 3;
            buf[offset] = b;
            buf[offset + 1] = g;
            buf[offset + 2] = r;
        }
    }
    return new Uint8Array(buf);
}

function createSolidPngBytes(width: number, height: number, rgba: readonly [number, number, number, number]): Uint8Array {
    const data = new Uint8Array(width * height * 4);
    for (let i = 0; i < width * height; i += 1) {
        data[i * 4] = rgba[0];
        data[i * 4 + 1] = rgba[1];
        data[i * 4 + 2] = rgba[2];
        data[i * 4 + 3] = rgba[3];
    }
    return encodePng({ width, height, channels: 4, data });
}

function insertExifOrientation(jpeg: Buffer, orientation: number): Buffer {
    const exif = Buffer.from([
        0xff, 0xe1, 0x00, 0x22, 0x45, 0x78, 0x69, 0x66, 0x00, 0x00, 0x49, 0x49, 0x2a, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x12,
        0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, orientation, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]);
    return Buffer.concat([jpeg.subarray(0, 2), exif, jpeg.subarray(2)]);
}

function createOrientedJpegBytes(width: number, height: number, color: string, orientation: number): Buffer {
    const canvas = createCanvas(width, height);
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = color;
    ctx.fillRect(0, 0, width, height);
    return insertExifOrientation(canvas.toBuffer('image/jpeg'), orientation);
}

function createQuadrantJpegBytes(orientation: number): Buffer {
    const canvas = createCanvas(64, 32);
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = '#ff0000';
    ctx.fillRect(0, 0, 32, 16);
    ctx.fillStyle = '#00ff00';
    ctx.fillRect(32, 0, 32, 16);
    ctx.fillStyle = '#0000ff';
    ctx.fillRect(0, 16, 32, 16);
    ctx.fillStyle = '#ffff00';
    ctx.fillRect(32, 16, 32, 16);
    return insertExifOrientation(canvas.toBuffer('image/jpeg', 98), orientation);
}

function parsePpmImage(buffer: Buffer) {
    let offset = 0;
    const readToken = () => {
        while (offset < buffer.length && (buffer[offset] === 0x20 || buffer[offset] === 0x0a || buffer[offset] === 0x0d || buffer[offset] === 0x09)) {
            offset += 1;
        }
        if (buffer[offset] === 0x23) {
            while (offset < buffer.length && buffer[offset] !== 0x0a) {
                offset += 1;
            }
            return readToken();
        }
        const start = offset;
        while (offset < buffer.length && buffer[offset] !== 0x20 && buffer[offset] !== 0x0a && buffer[offset] !== 0x0d && buffer[offset] !== 0x09) {
            offset += 1;
        }
        return buffer.subarray(start, offset).toString('ascii');
    };
    expect(readToken()).toBe('P6');
    const width = Number(readToken());
    const height = Number(readToken());
    expect(Number(readToken())).toBe(255);
    offset += 1;
    const pixels = buffer.subarray(offset);
    return {
        width,
        height,
        classify(x: number, y: number) {
            const index = (y * width + x) * 3;
            const r = pixels[index]!;
            const g = pixels[index + 1]!;
            const b = pixels[index + 2]!;
            if (r > 180 && g < 80 && b < 80) {
                return 'R';
            }
            if (r < 80 && g > 180 && b < 80) {
                return 'G';
            }
            if (r < 80 && g < 80 && b > 180) {
                return 'B';
            }
            if (r > 180 && g > 180 && b < 80) {
                return 'Y';
            }
            return `(${r},${g},${b})`;
        },
    };
}

async function createBookmarkedFillablePdf(filePath: string, title: string, fieldName: string, fieldValue: string) {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.Helvetica);
    const page = pdf.addPage([400, 300]);
    page.drawText(title, { font, size: 16, x: 36, y: 240 });
    const field = pdf.getForm().createTextField(fieldName);
    field.setText(fieldValue);
    field.addToPage(page, { x: 36, y: 160, width: 180, height: 28 });

    const outlineRootRef = pdf.context.nextRef();
    const outlineItemRef = pdf.context.nextRef();
    pdf.context.assign(
        outlineItemRef,
        pdf.context.obj({
            Title: PDFString.of(title),
            Parent: outlineRootRef,
            Dest: [page.ref, PDFName.of('Fit')],
        }),
    );
    pdf.context.assign(
        outlineRootRef,
        pdf.context.obj({
            Type: PDFName.of('Outlines'),
            First: outlineItemRef,
            Last: outlineItemRef,
            Count: 1,
        }),
    );
    pdf.catalog.set(PDFName.of('Outlines'), outlineRootRef);
    writeFileSync(filePath, await pdf.save({ useObjectStreams: false }));
}

function createTwoFrameTiffBytes(): Buffer {
    const frames = [
        { width: 140, height: 100, rgba: [40, 120, 210, 255] },
        { width: 100, height: 100, rgba: [30, 160, 80, 255] },
    ] as const;
    const payloads = frames.map(({ width, height, rgba }) => {
        const bytes = Buffer.alloc(width * height * 4);
        for (let offset = 0; offset < bytes.length; offset += 4) {
            bytes.set(rgba, offset);
        }
        return bytes;
    });
    const { header, firstDataOffset, totalByteLength } = encodeMultiPageTiffHeader(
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

async function createTitledCroppedAnnotatedPdf(filePath: string, title: string, markerText: string) {
    const pdf = await PDFDocument.create();
    pdf.setTitle(title);
    const font = await pdf.embedFont(StandardFonts.Helvetica);
    const page = pdf.addPage([612, 792]);
    page.setCropBox(36, 54, 540, 684);
    page.drawText(markerText, { font, size: 18, x: 72, y: 660, color: rgb(0.1, 0.1, 0.1) });

    const noteAnnot = pdf.context.obj({
        Type: PDFName.of('Annot'),
        Subtype: PDFName.of('Text'),
        Rect: [72, 600, 96, 624],
        Contents: PDFString.of('Preserved annotation note'),
        T: PDFString.of('QA Author'),
        F: 4,
    });
    const noteRef = pdf.context.register(noteAnnot);
    page.node.set(PDFName.of('Annots'), pdf.context.obj([noteRef]));

    writeFileSync(filePath, await pdf.save({ useObjectStreams: false }));
}

describe('desktop evb-engine image-to-PDF combine integration', () => {
    let workDir = '';
    let readerModule: WebAssembly.Module;
    let tileModule: WebAssembly.Module;

    beforeAll(async () => {
        workDir = mkdtempSync(join(tmpdir(), 'evb-desktop-image-combine-'));
        [readerModule, tileModule] = await Promise.all([
            compileWasmBinary(new Uint8Array(readFileSync(READER_WASM_PATH))),
            compileWasmBinary(new Uint8Array(readFileSync(TILE_WASM_PATH))),
        ]);
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
        if (workDir) {
            rmSync(workDir, { recursive: true, force: true });
        }
    });

    it('resolves the desktop evb-engine executable in unpackaged and packaged resource layouts', () => {
        const binaryName = process.platform === 'win32' ? 'evb-engine.exe' : 'evb-engine';
        const platformArch = `${process.platform}-${process.arch}`;

        const devRoot = join(workDir, 'dev-resolution');
        const devResourcesMarker = join(devRoot, 'resources', 'pdf-page-ops');
        const devStageBin = join(devRoot, '.tmp', 'evb-engine', platformArch, 'bin', binaryName);
        const devExisting = new Set([devResourcesMarker, devStageBin]);
        expect(
            resolveNativeExecutable(join(devRoot, 'electron'), 'evb-engine', {
                exists: (candidate) => devExisting.has(candidate),
            }),
        ).toBe(devStageBin);

        const packagedRoot = join(workDir, 'packaged-app');
        const packagedResources = join(packagedRoot, 'Resources');
        const packagedBinDir =
            process.platform === 'darwin'
                ? join(packagedRoot, 'MacOS', 'native-tools', 'evb-engine', platformArch, 'bin')
                : join(packagedResources, 'evb-engine', platformArch, 'bin');
        const packagedBin = join(packagedBinDir, binaryName);
        const packagedExisting = new Set([packagedBin]);
        const originalResourcesPath = Object.getOwnPropertyDescriptor(process, 'resourcesPath');
        Object.defineProperty(process, 'resourcesPath', {
            configurable: true,
            value: packagedResources,
        });
        try {
            expect(
                resolveNativeExecutable(join(packagedResources, 'app.asar', 'dist-electron'), 'evb-engine', {
                    exists: (candidate) => packagedExisting.has(candidate),
                }),
            ).toBe(packagedBin);
        } finally {
            if (originalResourcesPath) {
                Object.defineProperty(process, 'resourcesPath', originalResourcesPath);
            } else {
                Reflect.deleteProperty(process, 'resourcesPath');
            }
        }
    });

    it('reproduces the images-to-pdf golden fixture byte-for-byte through runDesktopEngine', async () => {
        const goldenOut = join(workDir, 'golden-images.pdf');
        const result = await runDesktopEngine(
            {
                kind: 'images-to-pdf',
                options: {
                    names: [...golden.names],
                    imagePageWidthPoints: golden.imagePageWidthPoints,
                },
            },
            golden.inputs.map((relativePath) => resolve(REPO_ROOT, relativePath)),
            { outputPath: goldenOut },
        );

        expect(result.output).toBe(goldenOut);
        expect(result.report.pageCount).toBe(golden.pageCount);
        const bytes = readFileSync(goldenOut);
        expect(sha256(bytes)).toBe(golden.sha256);
        checkWithExternalQpdf(goldenOut);
        const info = readExternalPdfInfo(goldenOut);
        if (info) {
            expect(Number(info.Pages)).toBe(golden.pageCount);
        }
    });

    it('combines diverse image formats deterministically with EXIF orientation, multi-frame TIFF, and monotonic progress', async () => {
        const pngPath = join(workDir, '01-rgba.png');
        const exifJpegPath = join(workDir, '02-exif-rot90.jpg');
        const twoFrameTiffPath = join(workDir, '03-two-frame.tif');
        const ppmPath = join(workDir, '04-color.ppm');
        const pgmPath = join(workDir, '05-gray.pgm');
        const bmpPath = join(workDir, '06-bitmap.bmp');

        writeFileSync(pngPath, createSolidPngBytes(120, 80, [200, 40, 80, 180]));
        // 160x80 landscape JPEG tagged EXIF Orientation=6 (90 deg CW -> upright portrait 80x160).
        writeFileSync(exifJpegPath, createOrientedJpegBytes(160, 80, '#224488', 6));
        writeFileSync(twoFrameTiffPath, createTwoFrameTiffBytes());
        writeFileSync(ppmPath, createPpmBytes(64, 48, 20, 180, 90));
        writeFileSync(pgmPath, createPgmBytes(48, 64, 128));
        writeFileSync(bmpPath, create24BitBmpBytes(40, 20, 45, 120, 210));

        const inputs = [pngPath, exifJpegPath, twoFrameTiffPath, ppmPath, pgmPath, bmpPath];
        const outA = join(workDir, 'multi-format-a.pdf');
        const outB = join(workDir, 'multi-format-b.pdf');
        const progressEvents: ICreatePdfFromInputPathsProgress[] = [];

        const producedA = await createPdfFileFromInputPaths(inputs, outA, {
            onProgress: (event) => progressEvents.push(event),
        });
        const producedB = await createPdfFileFromInputPaths(inputs, outB);

        expect(producedA).toBe(outA);
        expect(producedB).toBe(outB);

        const bytesA = readFileSync(outA);
        const bytesB = readFileSync(outB);
        expect(sha256(bytesA)).toBe(sha256(bytesB));
        checkWithExternalQpdf(outA);

        // 1 PNG + 1 JPEG + 2 TIFF frames + 1 PPM + 1 PGM + 1 BMP = 7 pages.
        const loaded = await PDFDocument.load(bytesA);
        expect(loaded.getPageCount()).toBe(7);

        // Page 2 is the EXIF-6 JPEG: its effective displayed orientation must be portrait (height > width).
        const exifPage = loaded.getPage(1);
        const rawSize = exifPage.getSize();
        const rot = ((exifPage.getRotation().angle % 360) + 360) % 360;
        const effectiveWidth = rot === 90 || rot === 270 ? rawSize.height : rawSize.width;
        const effectiveHeight = rot === 90 || rot === 270 ? rawSize.width : rawSize.height;
        expect(effectiveHeight).toBeGreaterThan(effectiveWidth);

        // Pages 3 and 4 come from the 2-frame TIFF: first 140x100 (landscape), second 100x100 (square).
        const tiffPage1 = loaded.getPage(2).getSize();
        const tiffPage2 = loaded.getPage(3).getSize();
        expect(tiffPage1.width).toBeGreaterThan(tiffPage1.height);
        expect(tiffPage2.width).toBeCloseTo(tiffPage2.height, 1);

        expect(progressEvents.length).toBeGreaterThan(0);
        expect(progressEvents.at(-1)).toMatchObject({
            processed: inputs.length,
            total: inputs.length,
            percent: 100,
        });
        for (let i = 1; i < progressEvents.length; i += 1) {
            expect(progressEvents[i]!.processed).toBeGreaterThanOrEqual(progressEvents[i - 1]!.processed);
        }
    });

    it('preserves mixed input ordering, primary PDF title, crop box, and annotations across PDF, DjVu, and raster images', async () => {
        const primaryPdf = join(workDir, 'mixed-primary.pdf');
        const pngPath = join(workDir, 'mixed-photo.png');
        const tiffPath = join(workDir, 'mixed-two-frame.tif');
        const djvuFixture = resolve(REPO_ROOT, 'tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu');

        await createTitledCroppedAnnotatedPdf(primaryPdf, 'Mixed Archive Title', 'PRIMARY_PAGE_MARKER');
        writeFileSync(pngPath, createSolidPngBytes(180, 90, [30, 150, 210, 255]));
        writeFileSync(tiffPath, createTwoFrameTiffBytes());

        // Case 1: PDF (1) -> PNG (1) -> DjVu (2) -> 2-frame TIFF (2) = 6 pages in strict order.
        const pdfFirstOut = join(workDir, 'mixed-pdf-first.pdf');
        await createPdfFileFromInputPaths([primaryPdf, pngPath, djvuFixture, tiffPath], pdfFirstOut);
        checkWithExternalQpdf(pdfFirstOut);

        const pdfFirstBytes = readFileSync(pdfFirstOut);
        const pdfFirstInfo = readExternalPdfInfo(pdfFirstOut);
        if (pdfFirstInfo) {
            expect(Number(pdfFirstInfo.Pages)).toBe(6);
            expect(pdfFirstInfo.Title).toBe('Mixed Archive Title');
        }

        // Verify via desktop engine getPageGeometry and viewer D9 evb-pdf-reader.wasm.
        const page1Geom = v.parse(
            PAGE_GEOMETRY_SCHEMA,
            (
                await runDesktopEngine(
                    { kind: 'pdf-operation', options: { operation: 'getPageGeometry', pages: [1] } },
                    [pdfFirstOut],
                )
            ).report.data,
        );
        expect(page1Geom.mediaBox.width).toBeCloseTo(612, 1);
        expect(page1Geom.mediaBox.height).toBeCloseTo(792, 1);
        expect(page1Geom.cropBox?.width).toBeCloseTo(540, 1);
        expect(page1Geom.cropBox?.height).toBeCloseTo(684, 1);

        const readerDoc = await openDocument({
            data: new Uint8Array(pdfFirstBytes),
            readerWasm: readerModule,
            tileWasm: tileModule,
        });
        try {
            expect(readerDoc.numPages).toBe(6);
            const metadata = await readerDoc.getMetadata();
            expect(metadata.title).toBe('Mixed Archive Title');

            const page1 = await readerDoc.getPage(1);
            expect(page1.view).toEqual([36, 54, 576, 738]);
            const page1Text = (await page1.getTextContent()).items
                .map((item) => ('str' in item ? item.str : ''))
                .join('');
            expect(page1Text).toContain('PRIMARY_PAGE_MARKER');

            const page1Annots = await page1.getAnnotations({ intent: 'display' });
            expect(page1Annots).toEqual(
                expect.arrayContaining([
                    expect.objectContaining({
                        subtype: 'Text',
                        contentsObj: expect.objectContaining({ str: 'Preserved annotation note' }),
                    }),
                ]),
            );

            // Page 2 is the 180x90 (2:1 landscape) PNG.
            const page2 = await readerDoc.getPage(2);
            const p2Width = page2.view[2]! - page2.view[0]!;
            const p2Height = page2.view[3]! - page2.view[1]!;
            expect(p2Width / p2Height).toBeCloseTo(2, 1);

            // Pages 5 & 6 are the 2-frame TIFF: landscape (140x100) then square (100x100).
            const page5 = await readerDoc.getPage(5);
            const page6 = await readerDoc.getPage(6);
            expect(page5.view[2]! - page5.view[0]!).toBeGreaterThan(page5.view[3]! - page5.view[1]!);
            expect(page6.view[2]! - page6.view[0]!).toBeCloseTo(page6.view[3]! - page6.view[1]!, 1);
        } finally {
            await readerDoc.loadingTask.destroy();
        }

        // Case 2: Image (1) -> PDF (1) -> DjVu (2) -> TIFF (2) = 6 pages with the annotated/cropped PDF strictly at page 2.
        const imageFirstOut = join(workDir, 'mixed-image-first.pdf');
        await createPdfFileFromInputPaths([pngPath, primaryPdf, djvuFixture, tiffPath], imageFirstOut);
        checkWithExternalQpdf(imageFirstOut);

        const imageFirstDoc = await openDocument({
            data: new Uint8Array(readFileSync(imageFirstOut)),
            readerWasm: readerModule,
            tileWasm: tileModule,
        });
        try {
            expect(imageFirstDoc.numPages).toBe(6);
            const page1 = await imageFirstDoc.getPage(1);
            expect((page1.view[2]! - page1.view[0]!) / (page1.view[3]! - page1.view[1]!)).toBeCloseTo(2, 1);

            const page2 = await imageFirstDoc.getPage(2);
            expect(page2.view).toEqual([36, 54, 576, 738]);
            const page2Text = (await page2.getTextContent()).items
                .map((item) => ('str' in item ? item.str : ''))
                .join('');
            expect(page2Text).toContain('PRIMARY_PAGE_MARKER');
            const page2Annots = await page2.getAnnotations({ intent: 'display' });
            expect(page2Annots).toEqual(
                expect.arrayContaining([
                    expect.objectContaining({
                        subtype: 'Text',
                        contentsObj: expect.objectContaining({ str: 'Preserved annotation note' }),
                    }),
                ]),
            );
        } finally {
            await imageFirstDoc.loadingTask.destroy();
        }
    });

    it('never overwrites an existing destination on final-progress abort, corrupt input, or blocked publication target', async () => {
        const pubDir = join(workDir, 'publication-safety');
        mkdirSync(pubDir, { recursive: true });
        const input1 = join(pubDir, 'p1.pgm');
        const input2 = join(pubDir, 'p2.pgm');
        const corruptInput = join(pubDir, 'corrupt.png');
        writeFileSync(input1, createPgmBytes(16, 16, 60));
        writeFileSync(input2, createPgmBytes(16, 16, 200));
        writeFileSync(corruptInput, Buffer.from('NOT-A-VALID-PNG', 'ascii'));

        // 1. Abort inside the final progress callback must never overwrite existing destination.
        const abortDest = join(pubDir, 'abort-destination.pdf');
        const sentinel = Buffer.from('%PDF-1.4\n%ORIGINAL-SENTINEL-MUST-SURVIVE-FINAL-ABORT\n%%EOF\n', 'ascii');
        writeFileSync(abortDest, sentinel);

        const abortController = new AbortController();
        const abortReason = new Error('Aborted at final progress');
        let sawFinalProgress = false;
        await expect(
            createPdfFileFromInputPaths([input1, input2], abortDest, {
                signal: abortController.signal,
                onProgress: (event) => {
                    if (event.processed === event.total) {
                        sawFinalProgress = true;
                        abortController.abort(abortReason);
                    }
                },
            }),
        ).rejects.toBe(abortReason);
        expect(sawFinalProgress).toBe(true);
        expect(readFileSync(abortDest).equals(sentinel)).toBe(true);

        // 2. Corrupt input must fail cleanly and leave an existing destination untouched.
        const corruptDest = join(pubDir, 'corrupt-destination.pdf');
        writeFileSync(corruptDest, sentinel);
        await expect(createPdfFileFromInputPaths([input1, corruptInput], corruptDest)).rejects.toThrow();
        expect(readFileSync(corruptDest).equals(sentinel)).toBe(true);

        // 3. Publication over an existing directory fails without touching directory contents.
        const blockedDir = join(pubDir, 'blocked-target.pdf');
        mkdirSync(blockedDir, { recursive: true });
        writeFileSync(join(blockedDir, 'retained.txt'), 'keep-me');
        await expect(createPdfFileFromInputPaths([input1, input2], blockedDir)).rejects.toThrow();
        expect(readFileSync(join(blockedDir, 'retained.txt'), 'utf8')).toBe('keep-me');

        // No stray sibling temp files left behind in the publication directory.
        expect(readdirSync(pubDir).sort()).toEqual([
            'abort-destination.pdf',
            'blocked-target.pdf',
            'corrupt-destination.pdf',
            'corrupt.png',
            'p1.pgm',
            'p2.pgm',
        ]);
    });

    it('preserves later documents bookmarks, form fields, disjoint tag trees, and default-off layers when combining files', async () => {
        const pdftoppm = resolveExternalPdfOracle('pdftoppm');
        const genText = resolve(REPO_ROOT, 'tests/fixtures/electron/generated-text.pdf');
        const layersTags = resolve(REPO_ROOT, 'tests/fixtures/electron/pdf-preservation/layers-and-tags.pdf');
        const taggedA = resolve(REPO_ROOT, 'tests/fixtures/electron/pdf-preservation/tagged.pdf');
        const taggedB = resolve(REPO_ROOT, 'tests/fixtures/electron/pdf-preservation/tagged-insert.pdf');

        // 1. Untagged PDF + default-OFF layered/tagged PDF keeps OCProperties, StructTreeRoot, MarkInfo, and pixel parity.
        const layeredOut = join(workDir, 'catalog-layers.pdf');
        await createPdfFileFromInputPaths([genText, layersTags], layeredOut);
        checkWithExternalQpdf(layeredOut);
        const layeredDoc = await PDFDocument.load(readFileSync(layeredOut));
        expect(layeredDoc.getPageCount()).toBe(2);
        expect(layeredDoc.catalog.has(PDFName.of('OCProperties'))).toBe(true);
        expect(layeredDoc.catalog.has(PDFName.of('StructTreeRoot'))).toBe(true);
        expect(layeredDoc.catalog.has(PDFName.of('MarkInfo'))).toBe(true);
        const origLayerPng = execFileSync(pdftoppm, ['-png', '-r', '100', '-f', '1', '-l', '1', '-singlefile', layersTags]);
        const combinedLayerPng = execFileSync(pdftoppm, ['-png', '-r', '100', '-f', '2', '-l', '2', '-singlefile', layeredOut]);
        expect(sha256(combinedLayerPng)).toBe(sha256(origLayerPng));

        // 2. Two tagged PDFs keep disjoint StructParents keys and a matching ParentTree.
        const taggedOut = join(workDir, 'catalog-tags.pdf');
        await createPdfFileFromInputPaths([taggedA, taggedB], taggedOut);
        checkWithExternalQpdf(taggedOut);
        const taggedDoc = await PDFDocument.load(readFileSync(taggedOut));
        const structParents = taggedDoc.getPages().map((page) => {
            const value = page.node.get(PDFName.of('StructParents'));
            return value instanceof PDFNumber ? value.asNumber() : null;
        });
        expect(structParents).toEqual([0, 1, 2]);
        const structRoot = taggedDoc.catalog.lookup(PDFName.of('StructTreeRoot'), PDFDict);
        const parentTree = structRoot.lookup(PDFName.of('ParentTree'), PDFDict);
        const nums = parentTree.lookup(PDFName.of('Nums'), PDFArray);
        const parentKeys: number[] = [];
        for (let index = 0; index < nums.size(); index += 2) {
            const key = nums.get(index);
            if (key instanceof PDFNumber) {
                parentKeys.push(key.asNumber());
            }
        }
        expect(parentKeys).toEqual([0, 1, 2]);

        // 3. PDF + PDF and image cover + PDF both retain later bookmarks and registered AcroForm fields/values.
        const bookA = join(workDir, 'catalog-book-a.pdf');
        const bookB = join(workDir, 'catalog-book-b.pdf');
        const coverPng = join(workDir, 'catalog-cover.png');
        await createBookmarkedFillablePdf(bookA, 'Chapter A', 'TextA', 'Alpha');
        await createBookmarkedFillablePdf(bookB, 'Chapter B', 'TextB', 'Beta');
        writeFileSync(coverPng, createSolidPngBytes(100, 100, [255, 255, 255, 255]));

        const readBookmarks = async (pdfPath: string) => {
            const doc = await openDocument({
                data: new Uint8Array(readFileSync(pdfPath)),
                readerWasm: readerModule,
                tileWasm: tileModule,
            });
            try {
                const outline = (await doc.getOutline()) ?? [];
                return outline.map((item) => ({
                    title: item.title,
                    pageNumber: item.pageIndex === null ? null : item.pageIndex + 1,
                }));
            } finally {
                await doc.loadingTask.destroy();
            }
        };

        const pairOut = join(workDir, 'catalog-pair.pdf');
        await createPdfFileFromInputPaths([bookA, bookB], pairOut);
        checkWithExternalQpdf(pairOut);
        expect(await readBookmarks(pairOut)).toEqual([
            { title: 'Chapter A', pageNumber: 1 },
            { title: 'Chapter B', pageNumber: 2 },
        ]);
        const pairDoc = await PDFDocument.load(readFileSync(pairOut));
        expect(pairDoc.getForm().getTextField('TextA').getText()).toBe('Alpha');
        expect(pairDoc.getForm().getTextField('TextB').getText()).toBe('Beta');

        const coverOut = join(workDir, 'catalog-cover-book.pdf');
        await createPdfFileFromInputPaths([coverPng, bookB], coverOut);
        checkWithExternalQpdf(coverOut);
        expect(await readBookmarks(coverOut)).toEqual([{ title: 'Chapter B', pageNumber: 2 }]);
        const coverDoc = await PDFDocument.load(readFileSync(coverOut));
        expect(coverDoc.getForm().getTextField('TextB').getText()).toBe('Beta');
    });

    it('combines indirect DjVu documents with PDFs in either input order without adding component files as extra outputs', async () => {
        const indirectDjvu = resolve(REPO_ROOT, 'tests/fixtures/djvu/sources/indirect/index.djvu');
        const genText = resolve(REPO_ROOT, 'tests/fixtures/electron/generated-text.pdf');
        const outDir = join(workDir, 'indirect-djvu-combine');
        mkdirSync(outDir, { recursive: true });

        const djvuFirstOut = join(outDir, 'djvu-first.pdf');
        const pdfFirstOut = join(outDir, 'pdf-first.pdf');
        await createPdfFileFromInputPaths([indirectDjvu, genText], djvuFirstOut);
        await createPdfFileFromInputPaths([genText, indirectDjvu], pdfFirstOut);

        for (const [pdfPath, pdfPageNumber] of [
            [djvuFirstOut, 3],
            [pdfFirstOut, 1],
        ] as const) {
            checkWithExternalQpdf(pdfPath);
            const readerDoc = await openDocument({
                data: new Uint8Array(readFileSync(pdfPath)),
                readerWasm: readerModule,
                tileWasm: tileModule,
            });
            try {
                expect(readerDoc.numPages).toBe(3);
                const page = await readerDoc.getPage(pdfPageNumber);
                const text = (await page.getTextContent()).items.map((item) => ('str' in item ? item.str : '')).join('');
                expect(text.trim().length).toBeGreaterThan(0);
            } finally {
                await readerDoc.loadingTask.destroy();
            }
        }

        expect(readdirSync(outDir).sort()).toEqual(['djvu-first.pdf', 'pdf-first.pdf']);
    });

    it('renders all eight EXIF JPEG orientations with matching quadrant colors including orientations 5 and 7', async () => {
        const pdftoppm = resolveExternalPdfOracle('pdftoppm');
        const jpegPaths: string[] = [];
        for (let orientation = 1; orientation <= 8; orientation += 1) {
            const path = join(workDir, `exif-quadrants-${orientation}.jpg`);
            writeFileSync(path, createQuadrantJpegBytes(orientation));
            jpegPaths.push(path);
        }

        const outPdf = join(workDir, 'exif-quadrants-all8.pdf');
        await createPdfFileFromInputPaths(jpegPaths, outPdf);
        checkWithExternalQpdf(outPdf);

        const expected = [
            { orientation: 1, width: 64, height: 32, quadrants: ['R', 'G', 'B', 'Y'] },
            { orientation: 2, width: 64, height: 32, quadrants: ['G', 'R', 'Y', 'B'] },
            { orientation: 3, width: 64, height: 32, quadrants: ['Y', 'B', 'G', 'R'] },
            { orientation: 4, width: 64, height: 32, quadrants: ['B', 'Y', 'R', 'G'] },
            { orientation: 5, width: 32, height: 64, quadrants: ['R', 'B', 'G', 'Y'] },
            { orientation: 6, width: 32, height: 64, quadrants: ['B', 'R', 'Y', 'G'] },
            { orientation: 7, width: 32, height: 64, quadrants: ['Y', 'G', 'B', 'R'] },
            { orientation: 8, width: 32, height: 64, quadrants: ['G', 'Y', 'R', 'B'] },
        ] as const;

        for (const entry of expected) {
            const ppm = parsePpmImage(
                execFileSync(pdftoppm, ['-r', '72', '-f', String(entry.orientation), '-l', String(entry.orientation), '-singlefile', outPdf]),
            );
            expect([ppm.width, ppm.height], `EXIF ${entry.orientation} dimensions`).toEqual([entry.width, entry.height]);
            const quadrants = [
                ppm.classify(Math.floor(ppm.width * 0.25), Math.floor(ppm.height * 0.25)),
                ppm.classify(Math.floor(ppm.width * 0.75), Math.floor(ppm.height * 0.25)),
                ppm.classify(Math.floor(ppm.width * 0.25), Math.floor(ppm.height * 0.75)),
                ppm.classify(Math.floor(ppm.width * 0.75), Math.floor(ppm.height * 0.75)),
            ];
            expect(quadrants, `EXIF ${entry.orientation} quadrants`).toEqual(entry.quadrants);
        }
    });
});
