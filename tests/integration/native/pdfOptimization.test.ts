import {execFile} from 'node:child_process';
import {existsSync} from 'node:fs';
import {mkdtemp, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {promisify} from 'node:util';
import {inflateSync} from 'node:zlib';
import {createCanvas} from '@napi-rs/canvas';
import {
    concatTransformationMatrix,
    drawObject,
    PDFDict,
    PDFDocument,
    PDFName,
    PDFRawStream,
    popGraphicsState,
    pushGraphicsState,
    setTextRenderingMode,
    StandardFonts,
    TextRenderingMode,
    type PDFRef,
} from 'pdf-lib';
import {afterAll, beforeAll, describe, expect, it, vi} from 'vitest';
import type {IPdfOptimizeOptions, IPdfOptimizeProgress} from '@contracts/electronApiDocuments';
import {createRequestId} from '@contracts/shared';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {runDesktopQpdfWasm, shutdownQpdfWasmWorkers} from '@electron/native-tools/qpdfWasmWorkerClient';
import {getQpdfLosslessRewriteArgs, QPDF_SUCCESS_EXIT_CODES} from '@pdf-core/qpdfCommands';
import {createCliPdfjsRenderers} from '@scripts/scanCleanupCliAdapters';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';

const execFileAsync = promisify(execFile);

const state = vi.hoisted(() => ({tempRoot: ''}));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        isReady: () => true,
        getPath: () => state.tempRoot,
    },
    BrowserWindow: class MockBrowserWindow {},
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.tempRoot,
}));

vi.mock('@electron/pdf/pdfRasterHost', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfRasterHost')>();
    return {
        ...actual,
        openPdfRasterJob: async (options: {sourcePath: string; scratchRoot?: string}) => {
            const renderers = createCliPdfjsRenderers(resolve('.'));
            const stageDir = await mkdtemp(join(options.scratchRoot ?? state.tempRoot, 'opt-raster-mock-'));
            const dummyPaths = {pdftoppmBinary: 'pdf-raster-host', qpdfBinary: 'qpdf'};
            let counter = 0;
            return {
                renderPage: async (req: {page: number; dpi: number; channels: 1 | 3; annotations: 'disable' | 'enable'}) => {
                    counter += 1;
                    const ppmPath = join(stageDir, `page-${String(req.page)}-${String(counter)}.ppm`);
                    await renderers.renderPagePpm(
                        dummyPaths,
                        () => {},
                        req.page,
                        options.sourcePath,
                        ppmPath,
                        req.dpi,
                        undefined,
                        undefined,
                        undefined,
                        undefined,
                        undefined,
                        req.annotations === 'disable' ? 'exclude' : 'include',
                    );
                    if (req.channels === 1) {
                        const raw = await readFile(ppmPath);
                        let newlines = 0;
                        let headerEnd = 0;
                        while (headerEnd < raw.length && newlines < 3) {
                            if (raw[headerEnd] === 0x0a) {
                                newlines += 1;
                            }
                            headerEnd += 1;
                        }
                        const dims = raw.subarray(0, headerEnd).toString('ascii').split(/\s+/u);
                        const width = Number(dims[1]);
                        const height = Number(dims[2]);
                        const grayHeader = Buffer.from(`P5\n${String(width)} ${String(height)}\n255\n`, 'ascii');
                        const gray = Buffer.allocUnsafe(grayHeader.length + width * height);
                        grayHeader.copy(gray, 0);
                        for (let i = 0, src = headerEnd, dst = grayHeader.length; i < width * height; i += 1, src += 3, dst += 1) {
                            gray[dst] = Math.round(0.299 * raw[src]! + 0.587 * raw[src + 1]! + 0.114 * raw[src + 2]!);
                        }
                        const pgmPath = join(stageDir, `page-${String(req.page)}-${String(counter)}.pgm`);
                        await writeFile(pgmPath, gray);
                        await rm(ppmPath, {force: true});
                        return {outputPath: pgmPath, bytes: gray.byteLength, width, height, channels: 1 as const};
                    }
                    const ppmStat = await stat(ppmPath);
                    return {outputPath: ppmPath, bytes: ppmStat.size, width: 0, height: 0, channels: 3 as const};
                },
                close: async (closeOptions?: {keepStagedOutputs?: boolean}) => {
                    await renderers.dispose();
                    if (!closeOptions?.keepStagedOutputs) {
                        await rm(stageDir, {recursive: true, force: true}).catch(() => undefined);
                    }
                },
                cleanupStagedOutputs: async () => {
                    await rm(stageDir, {recursive: true, force: true}).catch(() => undefined);
                },
            };
        },
    };
});

const SCAN_FIXTURE = resolve('tests/fixtures/optimize-searchable-ccitt.pdf');
const TYPESET_PHOTO_FIXTURE = resolve('tests/fixtures/optimize-typeset-photo.pdf');

async function extractText(pdfPath: string) {
    const pdftotext = resolveExternalPdfOracle('pdftotext');
    const {stdout} = await execFileAsync(pdftotext, [pdfPath, '-']);
    return stdout;
}

async function listImageDimensions(pdfPath: string) {
    const pdfimages = resolveExternalPdfOracle('pdfimages');
    const {stdout} = await execFileAsync(pdfimages, ['-list', pdfPath]);
    return stdout
        .split('\n')
        .filter((line) => /^\s*\d+\s+\d+\s+image\s/u.test(line))
        .map((line) => {
            const fields = line.trim().split(/\s+/u);
            return [Number(fields[3]), Number(fields[4])];
        });
}

interface IListedImage {
    page: number;
    width: number;
    height: number;
    encoding: string;
    xPpi: number;
    yPpi: number;
}

/** Every image `pdfimages -list` reports, with its encoding and placed resolution. */
async function listImages(pdfPath: string): Promise<IListedImage[]> {
    const pdfimages = resolveExternalPdfOracle('pdfimages');
    const {stdout} = await execFileAsync(pdfimages, ['-list', pdfPath]);
    return stdout
        .split('\n')
        .filter((line) => /^\s*\d+\s+\d+\s+image\s/u.test(line))
        .map((line) => {
            const fields = line.trim().split(/\s+/u);
            return {
                page: Number(fields[0]),
                width: Number(fields[3]),
                height: Number(fields[4]),
                encoding: fields[8] ?? '',
                xPpi: Number(fields[12]),
                yPpi: Number(fields[13]),
            };
        });
}

/** Deterministic photo-like pixels: smooth gradients with low-amplitude noise that Flate cannot pack. */
function photoPixels(width: number, height: number, channels: 1 | 3) {
    const pixels = new Uint8Array(width * height * channels);
    let seed = 0x2545f491;
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            seed = (Math.imul(seed, 1_103_515_245) + 12_345) >>> 0;
            const noise = ((seed >>> 16) % 17) - 8;
            for (let channel = 0; channel < channels; channel += 1) {
                const base = 40 + ((x * (channel + 2) + y * (3 - channel)) % 180);
                pixels[(y * width + x) * channels + channel] = Math.max(0, Math.min(255, base + noise));
            }
        }
    }
    return pixels;
}

/** A quality-100 RGB JPEG of `photoPixels`, as a scanner at its finest setting writes. */
async function photoJpeg(width: number, height: number) {
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    const image = context.createImageData(width, height);
    const rgb = photoPixels(width, height, 3);
    for (let index = 0; index < width * height; index += 1) {
        image.data[index * 4] = rgb[index * 3]!;
        image.data[index * 4 + 1] = rgb[index * 3 + 1]!;
        image.data[index * 4 + 2] = rgb[index * 3 + 2]!;
        image.data[index * 4 + 3] = 255;
    }
    context.putImageData(image, 0, 0);
    return canvas.encode('jpeg', 100);
}

/** Paints `image` over the whole page and puts searchable OCR text on it, invisible as a scan's text layer is. */
async function addHiddenOcrScanPage(pdf: PDFDocument, image: PDFRef, size: [number, number], ocrText: string) {
    const font = await pdf.embedFont(StandardFonts.Helvetica);
    const page = pdf.addPage(size);
    const name = page.node.newXObject('Scan', image);
    page.pushOperators(pushGraphicsState(), concatTransformationMatrix(size[0], 0, 0, size[1], 0, 0), drawObject(name), popGraphicsState());
    page.pushOperators(setTextRenderingMode(TextRenderingMode.Invisible));
    page.drawText(ocrText, {
        x: 10,
        y: size[1] - 24,
        size: 9,
        font,
    });
    page.pushOperators(setTextRenderingMode(TextRenderingMode.Fill));
    return page;
}

/** The decoded samples of the one image XObject the first page draws. */
async function readFirstPageImageSamples(pdfPath: string) {
    const pdf = await PDFDocument.load(await readFile(pdfPath));
    const xObjects = pdf.getPage(0).node.Resources()?.lookupMaybe(PDFName.of('XObject'), PDFDict);
    for (const [, ref] of xObjects?.entries() ?? []) {
        const stream = pdf.context.lookup(ref);
        if (stream instanceof PDFRawStream && stream.dict.get(PDFName.of('Subtype')) === PDFName.of('Image')) {
            const filter = stream.dict.get(PDFName.of('Filter'));
            return {
                filter: filter?.toString() ?? null,
                decodeParms: stream.dict.get(PDFName.of('DecodeParms'))?.toString() ?? null,
                samples: filter === PDFName.of('FlateDecode') ? new Uint8Array(inflateSync(stream.contents)) : stream.contents,
            };
        }
    }
    throw new Error(`No image XObject on page 1 of ${pdfPath}`);
}

const SCAN_300_PIXELS = {
    width: 600,
    height: 750,
} as const;
/** The page that paints `SCAN_300_PIXELS` at exactly 300 DPI. */
const SCAN_300_PAGE_SIZE: [number, number] = [(SCAN_300_PIXELS.width * 72) / 300, (SCAN_300_PIXELS.height * 72) / 300];

describe('desktop PDF optimization with source-only page preflight', () => {
    beforeAll(async () => {
        state.tempRoot = await mkdtemp(join(tmpdir(), 'evb-pdf-optimize-test-'));
        process.env.EVB_PDF_IMAGE_COMBINE_ENABLE = '1';
    });

    afterAll(async () => {
        shutdownPdfPageOpsWorkers();
        await shutdownQpdfWasmWorkers();
        if (state.tempRoot) {
            await rm(state.tempRoot, {
                recursive: true,
                force: true,
            });
        }
    });

    it('advances progress cleanly and leaves text-only PDFs untouched without saving a larger copy', async () => {
        const {optimizePdfToFile} = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, 'text-only-12.pdf');
        const outputPath = join(state.tempRoot, 'text-only-12-out.pdf');
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let pageNumber = 1; pageNumber <= 12; pageNumber += 1) {
            const page = pdf.addPage([612, 792]);
            page.drawText(`Born-digital text page ${pageNumber}`, {
                x: 72,
                y: 700,
                size: 12,
                font,
            });
        }
        await writeFile(inputPath, await pdf.save());
        const originalBytes = await readFile(inputPath);

        const events: IPdfOptimizeProgress[] = [];
        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            {preset: 'balancedScanned'},
            {
                requestId: createRequestId('opt-text'),
                onProgress: (progress) => events.push(progress),
            },
        );

        expect(result.outcome).toBe('not-smaller');
        expect(result.optimizedPages).toBe(0);
        expect(result.pageCount).toBe(12);
        expect(existsSync(outputPath)).toBe(false);
        expect(await readFile(inputPath)).toEqual(originalBytes);

        // Progress percents must be monotonically non-decreasing and reach 100%.
        for (let i = 1; i < events.length; i += 1) {
            expect(events[i]!.percent).toBeGreaterThanOrEqual(events[i - 1]!.percent);
        }
        expect(events.some((e) => e.phase === 'rendering' && e.processed === 12 && e.total === 12)).toBe(true);
        expect(events.some((e) => e.phase === 'assembling' && e.processed === 12 && e.total === 12)).toBe(true);
        expect(events.at(-1)?.phase).toBe('complete');
        expect(events.at(-1)?.percent).toBe(100);
    });

    it('still recompresses embedded photos on skipped typeset text pages while preserving text', async () => {
        const {optimizePdfToFile} = await import('@electron/features/documents/main/pdfOptimization');
        const outputPath = join(state.tempRoot, 'typeset-photo-out.pdf');
        const originalSize = (await stat(TYPESET_PHOTO_FIXTURE)).size;
        const originalText = await extractText(TYPESET_PHOTO_FIXTURE);

        const result = await optimizePdfToFile(
            TYPESET_PHOTO_FIXTURE,
            outputPath,
            {preset: 'balancedScanned'},
            {requestId: createRequestId('opt-photo')},
        );

        expect(result.outcome).toBe('saved');
        expect(result.optimizedPages).toBe(1);
        expect(existsSync(outputPath)).toBe(true);
        expect((await stat(outputPath)).size).toBeLessThanOrEqual(originalSize * 0.6);
        expect(await extractText(outputPath)).toBe(originalText);
        expect(await listImageDimensions(outputPath)).toEqual([[400, 300]]);
    });

    it('optimizes sparse eligible scan pages and embedded photos together in one mixed document', async () => {
        const {optimizePdfToFile} = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, 'mixed-sparse.pdf');
        const outputPath = join(state.tempRoot, 'mixed-sparse-out.pdf');
        const scanDoc = await PDFDocument.load(await readFile(SCAN_FIXTURE));
        const photoDoc = await PDFDocument.load(await readFile(TYPESET_PHOTO_FIXTURE));

        // Page layout:
        // 1: born-digital text (ineligible)
        // 2: searchable scan page 1 (eligible)
        // 3: born-digital text (ineligible)
        // 4: searchable scan page 2 (eligible)
        // 5: typeset page with large photo (ineligible for page replacement, eligible for image recompression)
        const mixed = await PDFDocument.create();
        const font = await mixed.embedFont(StandardFonts.Helvetica);
        const addTextPage = (label: string) => {
            const page = mixed.addPage([612, 792]);
            page.drawText(label, {
                x: 72,
                y: 700,
                size: 12,
                font,
            });
        };
        addTextPage('MIXED-DIGITAL-PAGE-ONE');
        const [scan1, scan2] = await mixed.copyPages(scanDoc, [0, 1]);
        mixed.addPage(scan1);
        addTextPage('MIXED-DIGITAL-PAGE-THREE');
        mixed.addPage(scan2);
        const [photoPage] = await mixed.copyPages(photoDoc, [0]);
        mixed.addPage(photoPage);
        await writeFile(inputPath, await mixed.save());
        const originalSize = (await stat(inputPath)).size;

        const events: IPdfOptimizeProgress[] = [];
        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            {preset: 'blackAndWhite'},
            {
                requestId: createRequestId('opt-mixed'),
                onProgress: (progress) => events.push(progress),
            },
        );

        expect(result.outcome).toBe('saved');
        expect(result.pageCount).toBe(5);
        // Both sparse scan pages (2 and 4) replaced + photo page (5) recompressed = 3 optimized pages.
        expect(result.optimizedPages).toBe(3);
        expect(existsSync(outputPath)).toBe(true);
        expect((await stat(outputPath)).size).toBeLessThan(originalSize * 0.5);

        const text = await extractText(outputPath);
        expect(text).toContain('MIXED-DIGITAL-PAGE-ONE');
        expect(text).toContain('Synthetic searchable scan page 1');
        expect(text).toContain('MIXED-DIGITAL-PAGE-THREE');
        expect(text).toContain('Synthetic searchable scan page 2');
        expect(text).toContain('A typeset book with a photograph');

        for (let i = 1; i < events.length; i += 1) {
            expect(events[i]!.percent).toBeGreaterThanOrEqual(events[i - 1]!.percent);
        }
        expect(events.at(-1)?.phase).toBe('complete');
    });

    // The old lossless path (`--stream-data=preserve --linearize`) kept every
    // stream byte for byte, so a PDF written without compression stayed as large.
    // The overhauled lossless preset compresses streams and keeps every pixel.
    it('shrinks an uncompressed PDF losslessly where the legacy preserve-and-linearize rewrite saved nothing', async () => {
        const {optimizePdfToFile} = await import('@electron/features/documents/main/pdfOptimization');
        const inputPath = join(state.tempRoot, 'uncompressed.pdf');
        const legacyPath = join(state.tempRoot, 'uncompressed-legacy.pdf');
        const outputPath = join(state.tempRoot, 'uncompressed-lossless.pdf');
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const width = 400;
        const height = 300;
        // A smooth gray chart: uncompressed raw samples, which Flate packs well.
        const samples = new Uint8Array(width * height);
        for (let y = 0; y < height; y += 1) {
            for (let x = 0; x < width; x += 1) {
                samples[y * width + x] = (x + y) % 256;
            }
        }
        const chart = pdf.context.register(
            pdf.context.stream(samples, {
                Type: 'XObject',
                Subtype: 'Image',
                Width: width,
                Height: height,
                BitsPerComponent: 8,
                ColorSpace: 'DeviceGray',
            }),
        );
        const page = pdf.addPage([612, 792]);
        page.pushOperators(
            pushGraphicsState(),
            concatTransformationMatrix(400, 0, 0, 300, 100, 400),
            drawObject(page.node.newXObject('Chart', chart)),
            popGraphicsState(),
        );
        for (let line = 0; line < 40; line += 1) {
            page.drawText(`Uncompressed report line ${line} keeps its searchable text.`, {
                x: 72,
                y: 360 - line * 8,
                size: 7,
                font,
            });
        }
        // Write every stream uncompressed, as some generators do.
        const uncompressed = await PDFDocument.load(await pdf.save({useObjectStreams: false}));
        for (const [ref, object] of uncompressed.context.enumerateIndirectObjects()) {
            if (object instanceof PDFRawStream && object.dict.get(PDFName.of('Filter')) === PDFName.of('FlateDecode')) {
                object.dict.delete(PDFName.of('Filter'));
                uncompressed.context.assign(ref, PDFRawStream.of(object.dict, new Uint8Array(inflateSync(object.contents))));
            }
        }
        await writeFile(inputPath, await uncompressed.save({useObjectStreams: true}));
        const originalSize = (await stat(inputPath)).size;
        const originalText = await extractText(inputPath);
        expect(originalText).toContain('Uncompressed report line 39');

        const legacy = await runDesktopQpdfWasm(getQpdfLosslessRewriteArgs(inputPath, legacyPath), {
            allowedExitCodes: [...QPDF_SUCCESS_EXIT_CODES],
            commandLabel: 'qpdf(legacy-lossless-rewrite)',
        });
        expect(QPDF_SUCCESS_EXIT_CODES, legacy.stderr).toContain(legacy.exitCode);
        const legacySize = (await stat(legacyPath)).size;
        expect(legacySize, 'the legacy preserve-and-linearize rewrite saves nothing on this fixture').toBeGreaterThanOrEqual(
            originalSize * 0.97,
        );

        const result = await optimizePdfToFile(inputPath, outputPath, {preset: 'lossless'}, {requestId: createRequestId('opt-lossless')});

        expect(result.outcome).toBe('saved');
        expect(result.validation?.isValid).toBe(true);
        const optimizedSize = (await stat(outputPath)).size;
        expect(result.originalBytes).toBe(originalSize);
        expect(result.optimizedBytes).toBe(optimizedSize);
        expect(optimizedSize).toBeLessThan(originalSize * 0.5);
        expect(optimizedSize).toBeLessThan(legacySize * 0.5);
        expect(result.diagnostics?.linearizeRequested).toBe(false);
        expect(await extractText(outputPath)).toBe(originalText);
        // Lossless: the chart's samples decode to exactly the bytes written.
        const optimizedImage = await readFirstPageImageSamples(outputPath);
        expect(optimizedImage.filter).toBe('/FlateDecode');
        expect(optimizedImage.decodeParms).toBeNull();
        expect(Buffer.from(optimizedImage.samples).equals(Buffer.from(samples))).toBe(true);
        expect(await listImages(outputPath)).toEqual([expect.objectContaining({width, height})]);
    });

    describe('300 DPI scans keep their resolution and hidden OCR text', () => {
        const OCR_TEXT = 'Hidden OCR 300 DPI';

        async function writeFlateScan(path: string) {
            const pdf = await PDFDocument.create();
            const image = pdf.context.register(
                pdf.context.flateStream(photoPixels(SCAN_300_PIXELS.width, SCAN_300_PIXELS.height, 3), {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: SCAN_300_PIXELS.width,
                    Height: SCAN_300_PIXELS.height,
                    BitsPerComponent: 8,
                    ColorSpace: 'DeviceRGB',
                }),
            );
            await addHiddenOcrScanPage(pdf, image, SCAN_300_PAGE_SIZE, OCR_TEXT);
            await writeFile(path, await pdf.save());
        }

        async function writeJpegScan(path: string) {
            const pdf = await PDFDocument.create();
            const image = await pdf.embedJpg(await photoJpeg(SCAN_300_PIXELS.width, SCAN_300_PIXELS.height));
            await addHiddenOcrScanPage(pdf, image.ref, SCAN_300_PAGE_SIZE, OCR_TEXT);
            await writeFile(path, await pdf.save());
        }

        const cases: Array<{label: string; options: IPdfOptimizeOptions}> = [
            {
                label: 'High quality',
                options: {preset: 'highQuality'},
            },
            {
                label: 'custom 300 DPI',
                options: {
                    preset: 'custom',
                    settings: {
                        mode: 'lossy',
                        maxDpi: 300,
                        jpegQuality: 84,
                    },
                },
            },
            {
                label: 'custom Keep original DPI',
                options: {
                    preset: 'custom',
                    settings: {
                        mode: 'lossy',
                        maxDpi: null,
                        jpegQuality: 84,
                    },
                },
            },
            {
                label: 'custom 600 DPI cap above the scan',
                options: {
                    preset: 'custom',
                    settings: {
                        mode: 'lossy',
                        maxDpi: 600,
                        jpegQuality: 84,
                    },
                },
            },
        ];

        for (const source of [
            {kind: 'Flate', write: writeFlateScan, sourceEncoding: 'image'},
            {kind: 'JPEG', write: writeJpegScan, sourceEncoding: 'jpeg'},
        ] as const) {
            for (const {label, options} of cases) {
                it(`shrinks a 300 DPI ${source.kind} scan with ${label} at its full 300 DPI pixel size`, async () => {
                    const {optimizePdfToFile} = await import('@electron/features/documents/main/pdfOptimization');
                    const slug = `${source.kind}-${label}`.replace(/\W+/gu, '-').toLowerCase();
                    const inputPath = join(state.tempRoot, `scan-300-${slug}.pdf`);
                    const outputPath = join(state.tempRoot, `scan-300-${slug}-out.pdf`);
                    await source.write(inputPath);
                    const originalSize = (await stat(inputPath)).size;
                    const sourceImages = await listImages(inputPath);
                    expect(sourceImages).toEqual([
                        expect.objectContaining({
                            ...SCAN_300_PIXELS,
                            encoding: source.sourceEncoding,
                            xPpi: 300,
                            yPpi: 300,
                        }),
                    ]);
                    expect(await extractText(inputPath)).toContain(OCR_TEXT);

                    const result = await optimizePdfToFile(inputPath, outputPath, options, {requestId: createRequestId('opt-300')});

                    expect(result.outcome, `the ${label} copy of a 300 DPI ${source.kind} scan is saved`).toBe('saved');
                    expect(result.validation?.isValid).toBe(true);
                    expect(result.optimizedPages).toBe(1);
                    const optimizedSize = (await stat(outputPath)).size;
                    expect(optimizedSize).toBeLessThan(originalSize);
                    expect(result.optimizedBytes).toBe(optimizedSize);
                    // Never resampled: neither downsampled below 300 DPI nor upscaled past it.
                    expect(await listImages(outputPath)).toEqual([
                        expect.objectContaining({
                            page: 1,
                            ...SCAN_300_PIXELS,
                            encoding: 'jpeg',
                            xPpi: 300,
                            yPpi: 300,
                        }),
                    ]);
                    expect(await extractText(outputPath)).toContain(OCR_TEXT);
                    const optimized = await PDFDocument.load(await readFile(outputPath));
                    expect(optimized.getPage(0).getSize()).toEqual({
                        width: SCAN_300_PAGE_SIZE[0],
                        height: SCAN_300_PAGE_SIZE[1],
                    });
                });
            }
        }
    });

    it('inspects byte breakdown, image DPI and page kinds without changing the PDF', async () => {
        const {inspectPdfOptimize} = await import('@electron/features/documents/main/pdfOptimizationPasses');
        const inputPath = join(state.tempRoot, 'inspect-mixed.pdf');
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const flateImage = pdf.context.register(
            pdf.context.flateStream(photoPixels(SCAN_300_PIXELS.width, SCAN_300_PIXELS.height, 3), {
                Type: 'XObject',
                Subtype: 'Image',
                Width: SCAN_300_PIXELS.width,
                Height: SCAN_300_PIXELS.height,
                BitsPerComponent: 8,
                ColorSpace: 'DeviceRGB',
            }),
        );
        // Page 1: a 300 DPI Flate scan with hidden OCR text.
        await addHiddenOcrScanPage(pdf, flateImage, SCAN_300_PAGE_SIZE, 'Inspected scan page');
        // Page 2: a 150 DPI JPEG scan (300 px over two inches).
        const jpeg = await pdf.embedJpg(await photoJpeg(300, 300));
        await addHiddenOcrScanPage(pdf, jpeg.ref, [144, 144], 'Inspected JPEG page');
        // Page 3: text only.
        pdf.addPage([612, 792]).drawText('Inspected text page', {
            x: 72,
            y: 700,
            size: 12,
            font,
        });
        await writeFile(inputPath, await pdf.save({useObjectStreams: false}));
        const before = await readFile(inputPath);
        const reloaded = await PDFDocument.load(before);
        const encodedLength = (ref: PDFRef) => {
            const stream = reloaded.context.lookup(ref);
            if (!(stream instanceof PDFRawStream)) {
                throw new Error('expected a raw stream');
            }
            return stream.contents.byteLength;
        };

        const report = await inspectPdfOptimize(inputPath, {});

        expect(report.format).toBe('evb-pdf-inspect-optimize');
        expect(report.pageCount).toBe(3);
        expect(report.isPartial).toBe(false);
        expect(report.bytesBreakdown.flateOrRawImages).toBe(encodedLength(flateImage));
        expect(report.bytesBreakdown.jpegImages).toBe(encodedLength(jpeg.ref));
        expect(report.bytesBreakdown.monochromeImages).toBe(0);
        expect(report.bytesBreakdown.otherImages).toBe(0);
        expect(report.bytesBreakdown.contentStreams).toBeGreaterThan(0);
        expect(report.imageSummary).toEqual({
            imageCount: 2,
            jpegCount: 1,
            flateOrRawCount: 1,
            monochromeCount: 0,
            minDpi: 150,
            maxDpi: 300,
            medianDpi: 225,
        });
        expect(report.pageSummary).toEqual({
            scannedEligiblePages: 2,
            mixedPages: 0,
            vectorOrTextOnlyPages: 1,
        });
        expect(await readFile(inputPath)).toEqual(before);
    });
});
