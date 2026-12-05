import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, open, readdir, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {promisify} from 'node:util';
import {decode as decodePng} from 'fast-png';
import {PDFDocument, PDFName, PDFNumber, PDFRawStream} from 'pdf-lib';
import {afterEach, describe, expect, it} from 'vitest';
import {
    createPdfPageOpsWasmRunner,
    executeDesktopPageOpsCommand,
    loadPdfPageOpsWasmModule,
    resolvePdfPageOpsWasmPath,
} from '@node-runtime/pdfPageOpsWasmRunner';
import {resolveScanCleanupCompactSourceBudget} from '@evb/scan-cleanup/core/policy/scanCleanupRepresentationPolicy';
import {detectSourceDpiDetails} from '@evb/scan-cleanup/core/sourceDpiDetection';
import {reduceScanCleanupRasterRows, toScanCleanupPageRasterSource} from '@evb/scan-cleanup/core/sourceRasterFacts';
import {extractPdfMrcLayersBatch} from '@evb/scan-cleanup/adapters/extractPdfMrcLayers';
import {createPdfJobDecryptScope, detectSourceDpiDetails as detectElectronSourceDpiDetails} from '@electron/pdf/sourceDpiDetection';
import {createPdfDerivedView, PdfDerivedViewError} from '@electron/pdf/pdfDerivedView';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {resolveOcrPipelinePaths} from '@electron/features/ocr/main/paths';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {scalePdfSourceDpiForUserUnit} from '@pdf-core/popplerPageGeometry';
import {resolveExternalPdfOracle} from '../../helpers/externalPdfOracle';
import type {IScanCleanupOptions} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {TScanCleanupRunCommand} from '@evb/scan-cleanup/core/types';

const execFileAsync = promisify(execFile);

const ORACLE_PDFIMAGES = resolveExternalPdfOracle('pdfimages');
const ORACLE_PDFTOPPM = resolveExternalPdfOracle('pdftoppm');
const WASM_PATH = resolvePdfPageOpsWasmPath();

function makeAutoScanCleanupOptions(): IScanCleanupOptions {
    return {
        outputMode: 'auto',
        binarization: 'auto',
        matchPageSize: false,
        cropContent: true,
        marginsMm: {top: 10, right: 10, bottom: 10, left: 10},
        dewarp: false,
        deskew: true,
        splitPages: 'auto',
        preserveOriginalQuality: false,
        pageOverrides: {},
    } as unknown as IScanCleanupOptions;
}

function parseExternalPdfImagesListOutput(output: string) {
    const lines = output
        .split(/\r?\n/u)
        .map((line) => line.trim())
        .filter(Boolean);
    return toScanCleanupPageRasterSource(
        reduceScanCleanupRasterRows(
            lines.flatMap((line) => {
                const parts = line.split(/\s+/u);
                const inline = parts[10] === '[inline]';
                return parts.length < (inline ? 13 : 14)
                    ? []
                    : [
                          {
                              pageNumber: Number.parseInt(parts[0] ?? '', 10),
                              type: parts[2] ?? '',
                              width: Number.parseInt(parts[3] ?? '', 10),
                              height: Number.parseInt(parts[4] ?? '', 10),
                              bitsPerComponent: Number.parseInt(parts[7] ?? '', 10),
                              objectId: inline ? 0 : Number.parseInt(parts[10] ?? '', 10),
                              xPpi: Number.parseInt(parts[inline ? 11 : 12] ?? '', 10),
                              yPpi: Number.parseInt(parts[inline ? 12 : 13] ?? '', 10),
                          },
                      ];
            }),
        ),
        true,
    );
}

// Real 16x24 sRGB JP2 fixtures decodable by OpenJPEG / Poppler pdftoppm (warm red-orange and cool teal-blue gradients).
const REAL_JP2_16X24_BG1 = Buffer.from(
    'AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAFGanAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAADDAAH/k8P1AwlxPMfwBAjYz+wGBEUewfeBAALwwPvAgAiGwPvAgAnXwPgCgHxgQAJlB8BwMAfGBAgEwPsA4A+MCAGZogPAfMEgPmDADy9kSwy2FrhTVsA+AOAfGFAQMRUOOo+xNsD6QsB8wUAPM/cQlA4+nUXFwHwiwHwigCIcCByRLAMYHkTAOCgHBiFvLVsXwHwiwHwiACIcaOEtLVzhHcARwBEANUkdZq2gCEB7wBHAEYA2oRlnann/2Q==',
    'base64',
);
const REAL_JP2_16X24_BG2 = Buffer.from(
    'AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAGAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAE/anAyY/9P/1EALwAAAAAAEAAAABgAAAAAAAAAAAAAABAAAAAYAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAC8AAH/k8D5gQAG0sfeBAMqx9gECCfB8AICwIQIwPvAgAncwPsA4A+MCAJtpwnAfSDgD4AQCP3cBMD4AoA+MCABnwPAfMEgPmDADy9kSwy2FmwnocA+AOAfGFAQMQwOOo+xNsD4wUB8wQAPLw499ufAfAHAfCKAIhwJLAMYHkTAOCgHBiFvLVsXwHwiwHwBgCIcaOEtLVziwBLAEQA2nZXUG2atoAiAZ23AEcARgDahGWdqef/Z',
    'base64',
);

async function wrapJp2FilesIntoPdf(jp2Paths: readonly string[], outputPath: string, widthPx: number, heightPx: number) {
    const wrapper = await PDFDocument.create();
    for (const jp2Path of jp2Paths) {
        const jp2Bytes = await readFile(jp2Path);
        const page = wrapper.addPage([widthPx, heightPx]);
        const imgRef = wrapper.context.register(
            PDFRawStream.of(
                wrapper.context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(widthPx),
                    Height: PDFNumber.of(heightPx),
                    ColorSpace: PDFName.of('DeviceRGB'),
                    BitsPerComponent: PDFNumber.of(8),
                    Filter: PDFName.of('JPXDecode'),
                }),
                jp2Bytes,
            ),
        );
        page.node.set(PDFName.of('Resources'), wrapper.context.obj({XObject: wrapper.context.obj({Im: imgRef})}));
        page.node.set(
            PDFName.of('Contents'),
            wrapper.context.register(wrapper.context.stream(`q ${String(widthPx)} 0 0 ${String(heightPx)} 0 0 cm /Im Do Q\n`)),
        );
    }
    await writeFile(outputPath, await wrapper.save({useObjectStreams: false}));
}

function parseBinaryPpm(bytes: Uint8Array) {
    let offset = 0;
    const tokens: string[] = [];
    while (tokens.length < 4 && offset < bytes.byteLength) {
        while (
            offset < bytes.byteLength &&
            (bytes[offset] === 0x20 || bytes[offset] === 0x0a || bytes[offset] === 0x0d || bytes[offset] === 0x09)
        ) {
            offset += 1;
        }
        if (bytes[offset] === 0x23) {
            while (offset < bytes.byteLength && bytes[offset] !== 0x0a) {
                offset += 1;
            }
            continue;
        }
        const start = offset;
        while (
            offset < bytes.byteLength &&
            bytes[offset] !== 0x20 &&
            bytes[offset] !== 0x0a &&
            bytes[offset] !== 0x0d &&
            bytes[offset] !== 0x09
        ) {
            offset += 1;
        }
        tokens.push(Buffer.from(bytes.subarray(start, offset)).toString('ascii'));
    }
    offset += 1; // Single whitespace byte separating maxval from raster data.
    return {
        magic: tokens[0],
        width: Number(tokens[1]),
        height: Number(tokens[2]),
        maxVal: Number(tokens[3]),
        pixels: bytes.subarray(offset),
    };
}

const scratchDirs: string[] = [];

async function createScratchDir() {
    const dir = await mkdtemp(join(tmpdir(), 'evb-w05-pdfimages-parity-'));
    scratchDirs.push(dir);
    return dir;
}

afterEach(async () => {
    await Promise.all(scratchDirs.splice(0).map((dir) => rm(dir, {recursive: true, force: true})));
});

function sha256Hex(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

function createDirectWasmAndNativeRunner(
    wasmRunner: ReturnType<typeof createPdfPageOpsWasmRunner>,
    wasmPath: string,
    calls: Array<{command: string; args: string[]}>,
): TScanCleanupRunCommand {
    return async (command, args) => {
        calls.push({command, args: [...args]});
        if (command === wasmPath) {
            return executeDesktopPageOpsCommand(wasmRunner, args);
        }
        const {stdout, stderr} = await execFileAsync(command, args, {
            maxBuffer: 32 * 1024 * 1024,
        });
        return {
            stdout,
            stderr,
            exitCode: 0,
        };
    };
}

/** Minimal valid JP2 (JPEG 2000) codestream header bytes (1x1 grayscale) so Poppler pdfimages -list / -all accepts it. */
function makeSyntheticJpxPayload(tag: string) {
    // Valid JP2 signature box + ftyp + jp2h (ihdr 1x1) + jp2c with tag bytes.
    const tagBytes = Buffer.from(tag, 'ascii');
    return Buffer.concat([
        Buffer.from([
            0x00, 0x00, 0x00, 0x0c, 0x6a, 0x50, 0x20, 0x20, 0x0d, 0x0a, 0x87, 0x0a, 0x00, 0x00, 0x00, 0x14, 0x66, 0x74, 0x79, 0x70, 0x6a,
            0x70, 0x32, 0x20, 0x00, 0x00, 0x00, 0x00, 0x6a, 0x70, 0x32, 0x20,
        ]),
        tagBytes,
    ]);
}

/** Minimal JBIG2 payload bytes (distinct per page/layer for exact byte-copy verification). */
function makeSyntheticJbig2Payload(tag: string) {
    return Buffer.concat([Buffer.from([0x00, 0x00, 0x00, 0x00, 0x30, 0x00, 0x01, 0x00, 0x00, 0x00, 0x13]), Buffer.from(tag, 'ascii')]);
}

function addMrcPageToDocument(
    doc: PDFDocument,
    options: {
        tag: string;
        userUnit?: number;
        decode?: [number, number];
        widthPt?: number;
        heightPt?: number;
        bgPx?: [number, number];
        fgPx?: [number, number];
        bgPayload?: Buffer;
        jbig2Globals?: boolean;
        transportWrapFg?: boolean;
    },
) {
    const widthPt = options.widthPt ?? 288;
    const heightPt = options.heightPt ?? 432;
    const [bgW, bgH] = options.bgPx ?? [400, 600];
    const [fgW, fgH] = options.fgPx ?? [1200, 1800];
    const {context} = doc;
    const page = doc.addPage([widthPt, heightPt]);
    if (options.userUnit !== undefined) {
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(options.userUnit));
    }

    const maskPayload = makeSyntheticJbig2Payload(`MASK-${options.tag}`);
    const maskDict = context.obj({
        Type: PDFName.of('XObject'),
        Subtype: PDFName.of('Image'),
        Width: PDFNumber.of(fgW),
        Height: PDFNumber.of(fgH),
        ColorSpace: PDFName.of('DeviceGray'),
        BitsPerComponent: PDFNumber.of(1),
        Filter: PDFName.of('JBIG2Decode'),
        ...(options.decode ? {Decode: options.decode} : {}),
    });
    if (options.jbig2Globals) {
        const globalsRef = context.register(PDFRawStream.of(context.obj({}), Buffer.from('GLOBALS')));
        maskDict.set(PDFName.of('DecodeParms'), context.obj({JBIG2Globals: globalsRef}));
    }
    const maskRef = context.register(PDFRawStream.of(maskDict, maskPayload));

    const fgPayload = makeSyntheticJpxPayload(`FG-${options.tag}`);
    const fgDict = context.obj({
        Type: PDFName.of('XObject'),
        Subtype: PDFName.of('Image'),
        Width: PDFNumber.of(fgW),
        Height: PDFNumber.of(fgH),
        ColorSpace: PDFName.of('DeviceRGB'),
        BitsPerComponent: PDFNumber.of(8),
        Filter: options.transportWrapFg ? [PDFName.of('FlateDecode'), PDFName.of('JPXDecode')] : PDFName.of('JPXDecode'),
        SMask: maskRef,
    });
    const fgRef = context.register(PDFRawStream.of(fgDict, fgPayload));

    const bgPayload = options.bgPayload ?? makeSyntheticJpxPayload(`BG-${options.tag}`);
    const bgDict = context.obj({
        Type: PDFName.of('XObject'),
        Subtype: PDFName.of('Image'),
        Width: PDFNumber.of(bgW),
        Height: PDFNumber.of(bgH),
        ColorSpace: PDFName.of('DeviceRGB'),
        BitsPerComponent: PDFNumber.of(8),
        Filter: PDFName.of('JPXDecode'),
    });
    const bgRef = context.register(PDFRawStream.of(bgDict, bgPayload));

    // Add an unpainted decoration XObject that must never be reported.
    const unusedRef = context.register(
        PDFRawStream.of(
            context.obj({
                Type: PDFName.of('XObject'),
                Subtype: PDFName.of('Image'),
                Width: PDFNumber.of(9999),
                Height: PDFNumber.of(9999),
                ColorSpace: PDFName.of('DeviceRGB'),
                BitsPerComponent: PDFNumber.of(8),
            }),
            Buffer.alloc(3),
        ),
    );

    const resources = context.obj({
        XObject: context.obj({
            Bg: bgRef,
            Fg: fgRef,
            Unused: unusedRef,
        }),
    });
    page.node.set(PDFName.of('Resources'), resources);
    const contentStream = context.register(
        context.stream(`q ${widthPt} 0 0 ${heightPt} 0 0 cm /Bg Do Q\nq ${widthPt} 0 0 ${heightPt} 0 0 cm /Fg Do Q\n`),
    );
    page.node.set(PDFName.of('Contents'), contentStream);

    return {
        bgPayload,
        fgPayload,
        maskPayload,
    };
}

function addPlainImagePage(doc: PDFDocument, widthPt: number, heightPt: number, pxW: number, pxH: number, userUnit?: number) {
    const {context} = doc;
    const page = doc.addPage([widthPt, heightPt]);
    if (userUnit !== undefined) {
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(userUnit));
    }
    const imgRef = context.register(
        PDFRawStream.of(
            context.obj({
                Type: PDFName.of('XObject'),
                Subtype: PDFName.of('Image'),
                Width: PDFNumber.of(pxW),
                Height: PDFNumber.of(pxH),
                ColorSpace: PDFName.of('DeviceGray'),
                BitsPerComponent: PDFNumber.of(8),
            }),
            Buffer.alloc(pxW * pxH),
        ),
    );
    page.node.set(PDFName.of('Resources'), context.obj({XObject: context.obj({Im: imgRef})}));
    page.node.set(PDFName.of('Contents'), context.register(context.stream(`q ${widthPt} 0 0 ${heightPt} 0 0 cm /Im Do Q\n`)));
}

describe('W05 range-backed pdfimages replacement (I1 inventory + I2 raw MRC extraction)', () => {
    it('matches bundled macOS pdfimages -list across nested Forms, repeated resources, unused resources, inline images, annotations, ties-to-even PPI, and non-unit UserUnit', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const doc = await PDFDocument.create();
        const {context} = doc;

        // Page 1: non-unit UserUnit (2.5) with 600x900 image painted on 144x216 pt -> raw 300 ppi, physical 120 ppi.
        addPlainImagePage(doc, 144, 216, 600, 900, 2.5);

        // Page 2: nested Form painted twice + unused XObject + inline image + visible annotation appearance + hidden annotation.
        const page2 = doc.addPage([288, 288]);
        const formImgRef = context.register(
            PDFRawStream.of(
                context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(400),
                    Height: PDFNumber.of(400),
                    ColorSpace: PDFName.of('DeviceGray'),
                    BitsPerComponent: PDFNumber.of(8),
                }),
                Buffer.alloc(16),
            ),
        );
        const innerFormRef = context.register(
            context.stream('q 1 0 0 1 0 0 cm /InnerIm Do Q', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 1, 1],
                Resources: {XObject: {InnerIm: formImgRef}},
            }),
        );
        const outerFormRef = context.register(
            context.stream('q 1 0 0 1 0 0 cm /InnerForm Do Q', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 1, 1],
                Matrix: [2, 0, 0, 2, 0, 0],
                Resources: {XObject: {InnerForm: innerFormRef}},
            }),
        );
        const unusedRef = context.register(
            PDFRawStream.of(
                context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(5000),
                    Height: PDFNumber.of(5000),
                    ColorSpace: PDFName.of('DeviceRGB'),
                    BitsPerComponent: PDFNumber.of(8),
                }),
                Buffer.alloc(3),
            ),
        );
        const annotImgRef = context.register(
            PDFRawStream.of(
                context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(100),
                    Height: PDFNumber.of(100),
                    ColorSpace: PDFName.of('DeviceGray'),
                    BitsPerComponent: PDFNumber.of(8),
                }),
                Buffer.alloc(16),
            ),
        );
        const visibleApRef = context.register(
            context.stream('q 1 0 0 1 0 0 cm /Stamp Do Q', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 1, 1],
                Resources: {XObject: {Stamp: annotImgRef}},
            }),
        );
        const hiddenAnnotImgRef = context.register(
            PDFRawStream.of(
                context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(2000),
                    Height: PDFNumber.of(2000),
                    ColorSpace: PDFName.of('DeviceGray'),
                    BitsPerComponent: PDFNumber.of(8),
                }),
                Buffer.alloc(16),
            ),
        );
        const hiddenApRef = context.register(
            context.stream('q 1 0 0 1 0 0 cm /Hidden Do Q', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 1, 1],
                Resources: {XObject: {Hidden: hiddenAnnotImgRef}},
            }),
        );
        page2.node.set(
            PDFName.of('Resources'),
            context.obj({
                XObject: context.obj({
                    Outer: outerFormRef,
                    Unused: unusedRef,
                }),
            }),
        );
        // Paint Outer twice (144x144 * 2 = 288x288 pt -> 100 ppi) plus inline 10x10 over 288 pt (2.5 -> ties-to-even 2 ppi)
        page2.node.set(
            PDFName.of('Contents'),
            context.register(
                context.stream(
                    'q 144 0 0 144 0 0 cm /Outer Do /Outer Do Q\n' +
                        'q 288 0 0 288 0 0 cm BI /W 10 /H 10 /BPC 8 /CS /G ID ' +
                        '0'.repeat(100) +
                        ' EI Q\n',
                ),
            ),
        );
        page2.node.set(
            PDFName.of('Annots'),
            context.obj([
                context.obj({
                    Type: PDFName.of('Annot'),
                    Subtype: PDFName.of('Stamp'),
                    Rect: [0, 0, 72, 72],
                    AP: context.obj({N: visibleApRef}),
                }),
                context.obj({
                    Type: PDFName.of('Annot'),
                    Subtype: PDFName.of('Stamp'),
                    F: PDFNumber.of(2), // Hidden
                    Rect: [0, 0, 72, 72],
                    AP: context.obj({N: hiddenApRef}),
                }),
            ]),
        );

        // Page 3: pure vector page (no images).
        const page3 = doc.addPage([200, 200]);
        page3.node.set(PDFName.of('Contents'), context.register(context.stream('0 0 100 100 re f\n')));

        const pdfPath = join(scratch, 'complex-parity.pdf');
        await writeFile(pdfPath, await doc.save({useObjectStreams: false}));

        const i1Calls: Array<{command: string; args: string[]}> = [];
        const i1Runner = createDirectWasmAndNativeRunner(wasmRunner, WASM_PATH!, i1Calls);
        const i1Result = await detectSourceDpiDetails(pdfPath, () => undefined, undefined, undefined, undefined, i1Runner, {
            pdfPageOpsBinary: WASM_PATH!,
        });

        expect(i1Calls.every((call) => call.command === WASM_PATH)).toBe(true);
        expect(i1Result.documentDpi).toBe(300);
        expect(await i1Result.getPageRaster(1)).toEqual({dpi: 300, width: 600, height: 900});
        expect(scalePdfSourceDpiForUserUnit((await i1Result.getPageRaster(1))!.dpi, 2.5)).toBe(120);
        expect(await i1Result.getPageRaster(2)).toEqual({dpi: 100, width: 400, height: 400});
        expect(await i1Result.getPageRaster(3)).toBeUndefined();
        expect(i1Result.compactLayeredPageCountComplete).toBe(true);

        const {stdout: oracleStdout} = await execFileAsync(ORACLE_PDFIMAGES, ['-list', pdfPath]);
        const oracleResult = parseExternalPdfImagesListOutput(oracleStdout);
        expect(i1Result.documentDpi).toBe(oracleResult.documentDpi);
        for (const pageNumber of [1, 2, 3]) {
            expect(await i1Result.getPageRaster(pageNumber)).toEqual(await oracleResult.getPageRaster(pageNumber));
        }
    });

    it('preserves compact-layer Auto growth guard parity across <0.5, =0.5, and >0.5 compact majorities vs macOS pdfimages', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);
        const options = makeAutoScanCleanupOptions();

        for (const scenario of [
            {name: 'below-half', compactPages: 1, totalPages: 3, expectBudget: false},
            {name: 'at-half', compactPages: 2, totalPages: 4, expectBudget: true},
            {name: 'above-half', compactPages: 3, totalPages: 4, expectBudget: true},
        ]) {
            const doc = await PDFDocument.create();
            for (let page = 1; page <= scenario.totalPages; page += 1) {
                if (page <= scenario.compactPages) {
                    addMrcPageToDocument(doc, {tag: `${scenario.name}-p${String(page)}`});
                } else {
                    addPlainImagePage(doc, 288, 432, 1200, 1800);
                }
            }
            const pdfBytes = await doc.save({useObjectStreams: false});
            const pdfPath = join(scratch, `majority-${scenario.name}.pdf`);
            await writeFile(pdfPath, pdfBytes);

            const i1Calls: Array<{command: string; args: string[]}> = [];
            const i1Runner = createDirectWasmAndNativeRunner(wasmRunner, WASM_PATH!, i1Calls);
            const i1Result = await detectSourceDpiDetails(pdfPath, () => undefined, undefined, undefined, undefined, i1Runner, {
                pdfPageOpsBinary: WASM_PATH!,
            });
            expect(i1Result.compactLayeredPageCount).toBe(scenario.compactPages);
            expect(i1Result.compactLayeredPageCountComplete).toBe(true);

            const i1Budget = resolveScanCleanupCompactSourceBudget({
                documentPageCount: scenario.totalPages,
                options,
                ...(i1Result.compactLayeredPageCount === undefined ? {} : {compactLayeredPageCount: i1Result.compactLayeredPageCount}),
                partialRun: false,
                sourceBytes: pdfBytes.byteLength,
            });
            expect(i1Budget !== null).toBe(scenario.expectBudget);

            const {stdout: oracleStdout} = await execFileAsync(ORACLE_PDFIMAGES, ['-list', pdfPath]);
            const oracleResult = parseExternalPdfImagesListOutput(oracleStdout);
            expect(i1Result.compactLayeredPageCount).toBe(oracleResult.compactLayeredPageCount);
            expect(i1Result.documentDpi).toBe(oracleResult.documentDpi);
            for (let p = 1; p <= scenario.totalPages; p += 1) {
                expect(await i1Result.getPageRaster(p)).toEqual(await oracleResult.getPageRaster(p));
            }
        }
    });

    it('extracts admitted batch MRC JPX/JBIG2 streams via I1+I2 byte-for-byte identically to macOS pdfimages -all with zero pdfimages/qpdf calls, and rejects JBIG2Globals/transport wrappers cleanly', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const doc = await PDFDocument.create();
        // Pages 1 & 2 embed real decodable 16x24 sRGB JP2 backgrounds so real bundled pdftoppm decodes real RGB PPM pixels.
        const page1Payloads = addMrcPageToDocument(doc, {
            tag: 'P1',
            decode: [1, 0],
            widthPt: 11.52,
            heightPt: 17.28,
            bgPx: [16, 24],
            fgPx: [48, 72],
            bgPayload: REAL_JP2_16X24_BG1,
        });
        const page2Payloads = addMrcPageToDocument(doc, {
            tag: 'P2',
            widthPt: 11.52,
            heightPt: 17.28,
            bgPx: [16, 24],
            fgPx: [48, 72],
            bgPayload: REAL_JP2_16X24_BG2,
        });
        // Page 3 has JBIG2Globals -> must be rejected cleanly by I2.
        addMrcPageToDocument(doc, {tag: 'P3-GLOBALS', jbig2Globals: true});
        // Page 4 has transport-wrapped Flate+JPX foreground -> must be rejected cleanly by I2.
        addMrcPageToDocument(doc, {tag: 'P4-WRAPPED', transportWrapFg: true});

        const pdfPath = join(scratch, 'mrc-batch.pdf');
        await writeFile(pdfPath, await doc.save({useObjectStreams: false}));

        const targets = [1, 2, 3, 4].map((pageNumber) => ({
            pageNumber,
            backgroundOutputPath: join(scratch, `bg-${String(pageNumber)}.ppm`),
            foregroundOutputPath: join(scratch, `fg-${String(pageNumber)}.jp2`),
            selectionMaskOutputPath: join(scratch, `mask-${String(pageNumber)}.jb2e`),
        }));

        const extractedBgInputs: string[] = [];
        const calls: Array<{command: string; args: string[]}> = [];
        const runCommand: TScanCleanupRunCommand = async (command, args) => {
            calls.push({command, args: [...args]});
            if (command === WASM_PATH) {
                return executeDesktopPageOpsCommand(wasmRunner, args);
            }
            if (command === '/combine') {
                const dashDash = args.indexOf('--');
                extractedBgInputs.push(...args.slice(dashDash + 1));
                // Verify the raw background JP2 files passed to combine match exact source bytes before cleanup!
                expect(sha256Hex(await readFile(extractedBgInputs[0]!))).toBe(sha256Hex(page1Payloads.bgPayload));
                expect(sha256Hex(await readFile(extractedBgInputs[1]!))).toBe(sha256Hex(page2Payloads.bgPayload));
                const outputIndex = args.indexOf('--output');
                await wrapJp2FilesIntoPdf(extractedBgInputs, args[outputIndex + 1]!, 16, 24);
                return {stdout: '', stderr: '', exitCode: 0};
            }
            throw new Error(`Unexpected command invoked: ${command}`);
        };

        const extracted = await extractPdfMrcLayersBatch({
            pdfPath,
            targets,
            pdfPageOpsBinary: WASM_PATH!,
            pdfImageCombineBinary: '/combine',
            runCommand,
            log: () => undefined,
            rasterConcurrency: 1,
        });

        // Only admitted straight pages 1 & 2 extracted; pages 3 (JBIG2Globals) and 4 (transport wrapper) declined cleanly.
        expect([...extracted.keys()].sort((a, b) => a - b)).toEqual([1, 2]);
        expect(calls.some((call) => call.command === '/qpdf')).toBe(false);
        expect(calls.some((call) => call.command.includes('pdfimages'))).toBe(false);
        expect(extracted.get(1)?.selectionMaskDecode).toBe('inverted');
        expect(extracted.get(2)?.selectionMaskDecode).toBe('default');

        const i2Bg1 = await readFile(targets[0]!.backgroundOutputPath);
        const i2Bg2 = await readFile(targets[1]!.backgroundOutputPath);
        const i2Fg1 = await readFile(targets[0]!.foregroundOutputPath);
        const i2Mask1 = await readFile(targets[0]!.selectionMaskOutputPath);
        const i2Fg2 = await readFile(targets[1]!.foregroundOutputPath);
        const i2Mask2 = await readFile(targets[1]!.selectionMaskOutputPath);
        expect(sha256Hex(i2Fg1)).toBe(sha256Hex(page1Payloads.fgPayload));
        expect(sha256Hex(i2Mask1)).toBe(sha256Hex(page1Payloads.maskPayload));
        expect(sha256Hex(i2Fg2)).toBe(sha256Hex(page2Payloads.fgPayload));
        expect(sha256Hex(i2Mask2)).toBe(sha256Hex(page2Payloads.maskPayload));

        // Verify real pdftoppm decoded 16x24 RGB background PPM dimensions and pixels!
        const parsedBg1 = parseBinaryPpm(i2Bg1);
        const parsedBg2 = parseBinaryPpm(i2Bg2);
        expect(parsedBg1).toMatchObject({magic: 'P6', width: 16, height: 24, maxVal: 255});
        expect(parsedBg2).toMatchObject({magic: 'P6', width: 16, height: 24, maxVal: 255});
        expect(parsedBg1.pixels.byteLength).toBe(16 * 24 * 3);
        expect(parsedBg2.pixels.byteLength).toBe(16 * 24 * 3);
        // Page 1 is warm red-orange (R >> B), page 2 is cool teal-blue (B >> R).
        expect(parsedBg1.pixels[0]!).toBeGreaterThan(parsedBg1.pixels[2]! + 100);
        expect(parsedBg2.pixels[2]!).toBeGreaterThan(parsedBg2.pixels[0]! + 100);

        // Compare foreground, mask, AND Op 47-decoded background PPM byte-for-byte against external Poppler oracle!
        {
            const rawPrefix = join(scratch, 'poppler-all');
            await execFileAsync(ORACLE_PDFIMAGES, ['-f', '1', '-l', '2', '-all', pdfPath, rawPrefix]);
            const popplerBg1Path = `${rawPrefix}-000.jp2`;
            const popplerBg2Path = `${rawPrefix}-003.jp2`;
            const popplerFg1 = await readFile(`${rawPrefix}-001.jp2`);
            const popplerMask1 = await readFile(`${rawPrefix}-002.jb2e`);
            const popplerFg2 = await readFile(`${rawPrefix}-004.jp2`);
            const popplerMask2 = await readFile(`${rawPrefix}-005.jb2e`);
            expect(sha256Hex(i2Fg1)).toBe(sha256Hex(popplerFg1));
            expect(sha256Hex(i2Mask1)).toBe(sha256Hex(popplerMask1));
            expect(sha256Hex(i2Fg2)).toBe(sha256Hex(popplerFg2));
            expect(sha256Hex(i2Mask2)).toBe(sha256Hex(popplerMask2));

            const popplerBgPdf = join(scratch, 'poppler-backgrounds.pdf');
            const popplerBgPrefix = join(scratch, 'poppler-bg-ppm');
            await wrapJp2FilesIntoPdf([popplerBg1Path, popplerBg2Path], popplerBgPdf, 16, 24);
            await execFileAsync(ORACLE_PDFTOPPM, ['-f', '1', '-l', '2', '-r', '72', popplerBgPdf, popplerBgPrefix]);
            const popplerBgPpm1 = await readFile(`${popplerBgPrefix}-1.ppm`);
            const popplerBgPpm2 = await readFile(`${popplerBgPrefix}-2.ppm`);
            expect(sha256Hex(i2Bg1)).toBe(sha256Hex(popplerBgPpm1));
            expect(sha256Hex(i2Bg2)).toBe(sha256Hex(popplerBgPpm2));
        }
    });

    it('never conflates incomplete inventory with an empty vector page and keeps compactLayeredPageCountComplete false with zero pdfimages fallback', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const doc = await PDFDocument.create();
        const {context} = doc;
        // Page 1: JPX image with /SMaskInData 1 -> I1 marks page 1 incomplete.
        const page1 = doc.addPage([288, 432]);
        const jpxRef = context.register(
            PDFRawStream.of(
                context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(600),
                    Height: PDFNumber.of(900),
                    ColorSpace: PDFName.of('DeviceRGB'),
                    BitsPerComponent: PDFNumber.of(8),
                    Filter: PDFName.of('JPXDecode'),
                    SMaskInData: PDFNumber.of(1),
                }),
                makeSyntheticJpxPayload('SMASKINDATA'),
            ),
        );
        page1.node.set(PDFName.of('Resources'), context.obj({XObject: context.obj({Im: jpxRef})}));
        page1.node.set(PDFName.of('Contents'), context.register(context.stream('q 288 0 0 432 0 0 cm /Im Do Q\n')));
        // Page 2: normal complete page.
        addPlainImagePage(doc, 288, 432, 1200, 1800);

        const pdfPath = join(scratch, 'incomplete-smaskindata.pdf');
        await writeFile(pdfPath, await doc.save({useObjectStreams: false}));

        const calls: Array<{command: string; args: string[]}> = [];
        const runner = createDirectWasmAndNativeRunner(wasmRunner, WASM_PATH!, calls);
        const partial = await detectSourceDpiDetails(pdfPath, () => undefined, undefined, undefined, undefined, runner, {
            pdfPageOpsBinary: WASM_PATH!,
        });
        expect(calls.every((call) => call.command === WASM_PATH)).toBe(true);
        expect(partial.compactLayeredPageCountComplete).toBe(false);
        expect(await partial.getPageRaster(1)).toBeUndefined();
        expect(await partial.getPageRaster(2)).toEqual({dpi: 300, width: 1200, height: 1800});
    });
});

// Real 16x24 generic-region JBIG2 checkerboard mask (85 bytes, lossless T.88).
const REAL_JBIG2_16X24_CHECKERBOARD = Buffer.from(
    'AAAAADAAAQAAABMAAAAQAAAAGAAAAAAAAAAAAQAAAAAAASYAAQAAACwAAAAQAAAAGAAAAAAAAAAAAAgD//3/Av7+/jjkBNhubZiAAxD/f/9//3//rA==',
    'base64',
);

// Real two-page shared-symbol JBIG2 fixture produced by `jbig2 -s -p -t 0.97` (64x32 px, crisp H/E glyphs).
const REAL_SHARED_JBIG2_GLOBALS = Buffer.from('AAAAAAABAAAAAC0AAAP//f8C/v7+AAAAAgAAAAI6T7hXbAP/WYSFELdxCgcnnSKUaAzFSTof/6w=', 'base64');
const REAL_SHARED_JBIG2_PAGE1 = Buffer.from(
    'AAAAATAAAQAAABMAAABAAAAAIAAAAAAAAAAAAAAAAAAAAgYiAAEAAAAfAAAAQAAAACAAAAAAAAAAAAAAAAAAAASeVodAyW//rA==',
    'base64',
);
const REAL_SHARED_JBIG2_PAGE2 = Buffer.from(
    'AAAAAzAAAQAAABMAAABAAAAAIAAAAAAAAAAAAAAAAAAABAYiAAEAAAAfAAAAQAAAACAAAAAAAAAAAAAAAAAAAASeVpegC3//rA==',
    'base64',
);

function buildRawPdfFromObjects(objects: ReadonlyArray<string | Buffer>): Buffer {
    const chunks: Buffer[] = [Buffer.from('%PDF-1.7\n', 'ascii')];
    const offsets: number[] = [0];
    let pos = chunks[0]!.byteLength;
    for (let i = 0; i < objects.length; i += 1) {
        offsets.push(pos);
        const header = Buffer.from(`${String(i + 1)} 0 obj\n`, 'ascii');
        const body = typeof objects[i] === 'string' ? Buffer.from(objects[i] as string, 'ascii') : (objects[i] as Buffer);
        const footer = Buffer.from('\nendobj\n', 'ascii');
        chunks.push(header, body, footer);
        pos += header.byteLength + body.byteLength + footer.byteLength;
    }
    const xrefPos = pos;
    let xref = `xref\n0 ${String(offsets.length)}\n0000000000 65535 f \n`;
    for (let i = 1; i < offsets.length; i += 1) {
        xref += `${String(offsets[i]!).padStart(10, '0')} 00000 n \n`;
    }
    xref += `trailer\n<< /Root 1 0 R /Size ${String(offsets.length)} >>\nstartxref\n${String(xrefPos)}\n%%EOF\n`;
    chunks.push(Buffer.from(xref, 'ascii'));
    return Buffer.concat(chunks);
}

function pdfStreamObj(dictExtra: string, data: string | Buffer): Buffer {
    const body = typeof data === 'string' ? Buffer.from(data, 'ascii') : data;
    return Buffer.concat([
        Buffer.from(`<< ${dictExtra} /Length ${String(body.byteLength)} >>\nstream\n`, 'ascii'),
        body,
        Buffer.from('\nendstream', 'ascii'),
    ]);
}

function packGray8MaskPixels(grayPixels: Uint8Array, width: number, height: number): Buffer {
    const stride = Math.ceil(width / 8);
    const out = Buffer.alloc(stride * height);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            const v = grayPixels[y * width + x]!;
            expect(v === 0 || v === 255).toBe(true);
            if (v === 255) {
                out[y * stride + Math.floor(x / 8)]! |= 0x80 >> (x % 8);
            }
        }
    }
    return out;
}

describe('P2-04 page-ops: ExtGState groups, I3 decoded MRC, JBIG2Globals verdict, file-backed Op 47 exact raster', () => {
    it('traverses ExtGState transparency groups identically to pdfimages -list across empty, twice, repeat, scaled, indirect /G, Alpha/Luminosity, null reset, and hidden OCG leakage', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const imgObj = pdfStreamObj(
            '/Type /XObject /Subtype /Image /Width 3 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8',
            Buffer.from([0, 255, 0, 255, 0, 255]),
        );
        const groupObj = pdfStreamObj(
            '/Type /XObject /Subtype /Form /BBox [0 0 96 80] /Group << /S /Transparency /CS /DeviceGray >> /Resources << /XObject << /Im 7 0 R >> >>',
            'q 96 0 0 80 0 0 cm /Im Do Q',
        );

        const scenarios: ReadonlyArray<{
            id: string;
            cmd: string;
            expectedCount: number;
            expectedXPpi: number;
            expectedYPpi: number;
            expectedExactYPpi: number;
        }> = [
            {
                id: 'group',
                cmd: 'q /S gs 1 0 0 rg 0 0 96 80 re f Q',
                expectedCount: 1,
                expectedXPpi: 2,
                expectedYPpi: 2,
                expectedExactYPpi: 1.8,
            },
            {id: 'group-empty', cmd: 'q /S gs Q', expectedCount: 1, expectedXPpi: 2, expectedYPpi: 2, expectedExactYPpi: 1.8},
            {
                id: 'group-twice',
                cmd: 'q /S gs 0 0 10 10 re f 20 0 10 10 re f Q',
                expectedCount: 1,
                expectedXPpi: 2,
                expectedYPpi: 2,
                expectedExactYPpi: 1.8,
            },
            {id: 'group-repeat', cmd: 'q /S gs /S gs Q', expectedCount: 2, expectedXPpi: 2, expectedYPpi: 2, expectedExactYPpi: 1.8},
            {
                id: 'group-scaled',
                cmd: 'q 2 0 0 2 0 0 cm /S gs Q',
                expectedCount: 1,
                expectedXPpi: 1,
                expectedYPpi: 0,
                expectedExactYPpi: 0.9,
            },
        ];

        for (const s of scenarios) {
            const pdfBytes = buildRawPdfFromObjects([
                '<< /Type /Catalog /Pages 2 0 R >>',
                '<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 96 80] >>',
                '<< /Type /Page /Parent 2 0 R /Resources << /ExtGState << /S 5 0 R >> >> /Contents 4 0 R >>',
                pdfStreamObj('', s.cmd),
                '<< /Type /ExtGState /SMask << /S /Luminosity /G 6 0 R >> >>',
                groupObj,
                imgObj,
            ]);
            const pdfPath = join(scratch, `${s.id}.pdf`);
            await writeFile(pdfPath, pdfBytes);

            const inspected = JSON.parse(
                executeDesktopPageOpsCommand(wasmRunner, ['inspect-scan-cleanup-pdf', '--input', pdfPath, '--pages', '1']).stdout,
            ) as {
                pages: Array<{
                    rasterInventoryComplete: boolean;
                    rasterUses: Array<{
                        actualObjectNumber: number;
                        widthPx: number;
                        heightPx: number;
                        xPpi: number;
                        yPpi: number;
                        placement: [number, number, number, number, number, number];
                        inSoftMaskGroup?: boolean;
                    }>;
                }>;
            };
            expect(inspected.pages[0]?.rasterInventoryComplete, s.id).toBe(true);
            const uses = inspected.pages[0]!.rasterUses;
            expect(uses, s.id).toHaveLength(s.expectedCount);
            for (const use of uses) {
                expect(use.actualObjectNumber, s.id).toBe(7);
                expect(use.widthPx, s.id).toBe(3);
                expect(use.heightPx, s.id).toBe(2);
                expect(use.xPpi, s.id).toBe(s.expectedXPpi);
                expect(use.yPpi, s.id).toBe(s.expectedYPpi);
                expect(use.inSoftMaskGroup, s.id).toBe(true);
                const exactYPpi = (use.heightPx * 72) / Math.hypot(use.placement[2], use.placement[3]);
                expect(exactYPpi, s.id).toBeCloseTo(s.expectedExactYPpi, 6);
            }

            {
                const {stdout} = await execFileAsync(ORACLE_PDFIMAGES, ['-list', pdfPath]);
                const dataLines = stdout
                    .trim()
                    .split('\n')
                    .slice(2)
                    .filter((l) => l.trim().length > 0);
                expect(dataLines, `${s.id} vs pdfimages -list`).toHaveLength(s.expectedCount);
                for (const line of dataLines) {
                    const cols = line.trim().split(/\s+/u);
                    expect(Number(cols[10]), `${s.id} object ID`).toBe(7);
                    expect(Number.parseInt(cols[12]!, 10), `${s.id} x-ppi`).toBe(s.expectedXPpi);
                    expect(Number.parseInt(cols[13]!, 10), `${s.id} y-ppi`).toBe(s.expectedYPpi);
                }
            }
        }
    });

    it('runs Operation 48 (extract-mrc-decoded / I3) on real three-plane MRC PDFs matching pdfimages -png on default & inverted /Decode, odd widths 1/9/17, and raw JP2 foreground', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const imgHeader = '/Type /XObject /Subtype /Image /Width 16 /Height 24';
        const expectedDefaultPacked = Buffer.from(Array.from({length: 24}, (_, y) => (y % 2 === 0 ? [0x55, 0xaa] : [0xaa, 0x55])).flat());
        const expectedInvertedPacked = Buffer.from(expectedDefaultPacked.map((b) => ~b & 0xff));

        for (const variant of [
            {name: 'std', decode: '[0 1]', expectedPacked: expectedDefaultPacked, expectedSourcePol: 'default'},
            {name: 'inv', decode: '[1 0]', expectedPacked: expectedInvertedPacked, expectedSourcePol: 'inverted'},
        ]) {
            const pdfBytes = buildRawPdfFromObjects([
                '<< /Type /Catalog /Pages 2 0 R >>',
                '<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 16 24] >>',
                '<< /Type /Page /Parent 2 0 R /Resources << /XObject << /Bg 5 0 R /Fg 6 0 R >> >> /Contents 4 0 R >>',
                pdfStreamObj('', 'q 16 0 0 24 0 0 cm /Bg Do /Fg Do Q'),
                pdfStreamObj(`${imgHeader} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode`, REAL_JP2_16X24_BG1),
                pdfStreamObj(`${imgHeader} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode /SMask 7 0 R`, REAL_JP2_16X24_BG2),
                pdfStreamObj(
                    `${imgHeader} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode /Decode ${variant.decode}`,
                    REAL_JBIG2_16X24_CHECKERBOARD,
                ),
            ]);
            const pdfPath = join(scratch, `i3-${variant.name}.pdf`);
            await writeFile(pdfPath, pdfBytes);

            const bgOut = join(scratch, `i3-${variant.name}-bg.png`);
            const fgOut = join(scratch, `i3-${variant.name}-fg.jp2`);
            const maskOut = join(scratch, `i3-${variant.name}-mask.png`);

            const res = executeDesktopPageOpsCommand(wasmRunner, [
                'extract-mrc-decoded',
                '--input',
                pdfPath,
                '--page',
                '1',
                '--background-output',
                bgOut,
                '--foreground-output',
                fgOut,
                '--selection-mask-output',
                maskOut,
            ]);
            const receipt = JSON.parse(res.stdout) as {
                status: string;
                selectionMaskDecode: string;
                sourceDecodePolarity: string;
                background: {
                    widthPx: number;
                    heightPx: number;
                    sampleCompatibility: string;
                    byteLength: number;
                    path: string;
                    partialPath: string;
                    targetPath: string;
                };
                foreground: {widthPx: number; heightPx: number; byteLength: number; path: string; partialPath: string; targetPath: string};
                selectionMask: {
                    widthPx: number;
                    heightPx: number;
                    byteLength: number;
                    path: string;
                    partialPath: string;
                    targetPath: string;
                };
            };
            expect(receipt.status).toBe('extracted');
            expect(receipt.selectionMaskDecode).toBe('default');
            expect(receipt.sourceDecodePolarity).toBe(variant.expectedSourcePol);
            expect(receipt.background.sampleCompatibility).toBe('exact');

            // Tuple mode writes ONLY private exclusive 0o600 partial files and never publishes over caller destinations (S1).
            expect(existsSync(bgOut)).toBe(false);
            expect(existsSync(fgOut)).toBe(false);
            expect(existsSync(maskOut)).toBe(false);
            expect(receipt.background.path).toBe(receipt.background.partialPath);
            expect(receipt.foreground.path).toBe(receipt.foreground.partialPath);
            expect(receipt.selectionMask.path).toBe(receipt.selectionMask.partialPath);
            expect(receipt.background.targetPath).toBe(bgOut);
            expect(receipt.foreground.targetPath).toBe(fgOut);
            expect(receipt.selectionMask.targetPath).toBe(maskOut);
            for (const partialPath of [receipt.background.partialPath, receipt.foreground.partialPath, receipt.selectionMask.partialPath]) {
                const st = await stat(partialPath);
                expect(st.isFile()).toBe(true);
                if (process.platform !== 'win32') {
                    expect(st.mode & 0o777).toBe(0o600);
                }
            }

            // Foreground JP2 must be byte-for-byte identical to the source stream.
            const fgBytes = await readFile(receipt.foreground.partialPath);
            expect(sha256Hex(fgBytes)).toBe(sha256Hex(REAL_JP2_16X24_BG2));

            // Selection mask must be single-channel gray8 PNG (0/255) whose 48 repacked bytes match polarity exactly.
            const maskPng = decodePng(await readFile(receipt.selectionMask.partialPath));
            expect(maskPng.width).toBe(16);
            expect(maskPng.height).toBe(24);
            expect(maskPng.channels).toBe(1);
            expect(maskPng.depth).toBe(8);
            const repackedMask = packGray8MaskPixels(maskPng.data as Uint8Array, 16, 24);
            expect(repackedMask.equals(variant.expectedPacked)).toBe(true);

            // Background PNG must be 16x24 8-bit RGB decoded via OpenJPEG exact path.
            const bgPng = decodePng(await readFile(receipt.background.partialPath));
            expect(bgPng.width).toBe(16);
            expect(bgPng.height).toBe(24);
            expect(bgPng.channels).toBe(3);
            expect(bgPng.depth).toBe(8);

            {
                const popPrefix = join(scratch, `pop-i3-${variant.name}`);
                await execFileAsync(ORACLE_PDFIMAGES, ['-png', pdfPath, popPrefix]);
                const popMaskPng = decodePng(await readFile(`${popPrefix}-002.png`));
                expect(Buffer.from(popMaskPng.data as Uint8Array).equals(repackedMask)).toBe(true);
                const popBgPng = decodePng(await readFile(`${popPrefix}-000.png`));
                expect(Buffer.from(bgPng.data as Uint8Array).equals(Buffer.from(popBgPng.data as Uint8Array))).toBe(true);
            }
        }

        // S1 regression: existing destination file is NEVER overwritten or deleted when a sibling output target is invalid (EISDIR),
        // nor when extraction succeeds into private exclusive partial files.
        const s1Dir = join(scratch, 's1-tuple-safety');
        await mkdir(s1Dir, {recursive: true});
        const existingBgPath = join(s1Dir, 'bg.png');
        const invalidFgDirPath = join(s1Dir, 'fg-is-a-dir.jp2');
        const maskPath = join(s1Dir, 'mask.png');
        await writeFile(existingBgPath, 'existing-destination-sentinel', 'utf8');
        await mkdir(invalidFgDirPath);

        const stdPdfPath = join(scratch, 'i3-std.pdf');
        expect(() =>
            executeDesktopPageOpsCommand(wasmRunner, [
                'extract-mrc-decoded',
                '--input',
                stdPdfPath,
                '--page',
                '1',
                '--background-output',
                existingBgPath,
                '--foreground-output',
                invalidFgDirPath,
                '--selection-mask-output',
                maskPath,
            ]),
        ).toThrow(/EISDIR/u);
        expect(await readFile(existingBgPath, 'utf8')).toBe('existing-destination-sentinel');
        // No leftover runner partial files after failure.
        expect((await readdir(s1Dir)).sort()).toEqual(['bg.png', 'fg-is-a-dir.jp2']);

        // Even with all three targets valid, pre-existing bg.png stays untouched because publication is the caller's job.
        const validFgPath = join(s1Dir, 'fg.jp2');
        const okRes = executeDesktopPageOpsCommand(wasmRunner, [
            'extract-mrc-decoded',
            '--input',
            stdPdfPath,
            '--page',
            '1',
            '--background-output',
            existingBgPath,
            '--foreground-output',
            validFgPath,
            '--selection-mask-output',
            maskPath,
        ]);
        const okReceipt = JSON.parse(okRes.stdout) as {
            status: string;
            background: {partialPath: string};
            foreground: {partialPath: string};
            selectionMask: {partialPath: string};
        };
        expect(okReceipt.status).toBe('extracted');
        expect(await readFile(existingBgPath, 'utf8')).toBe('existing-destination-sentinel');
        expect(existsSync(validFgPath)).toBe(false);
        expect(existsSync(maskPath)).toBe(false);
        expect(existsSync(okReceipt.background.partialPath)).toBe(true);
        expect(existsSync(okReceipt.foreground.partialPath)).toBe(true);
        expect(existsSync(okReceipt.selectionMask.partialPath)).toBe(true);
    });

    it('returns unsupported: jbig2-globals from both I2 and I3 on a real two-page shared-symbol JBIG2 fixture in both polarities and writes no file', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const doc = await PDFDocument.create();
        const {context} = doc;
        const globalsRef = context.register(PDFRawStream.of(context.obj({}), REAL_SHARED_JBIG2_GLOBALS));

        const pagesMeta: Array<{pageNumber: number; maskObjNum: number; fgObjNum: number; maskLen: number}> = [];
        for (const spec of [
            {pageNumber: 1, maskBytes: REAL_SHARED_JBIG2_PAGE1, decode: [0, 1], arrayParms: false},
            {pageNumber: 2, maskBytes: REAL_SHARED_JBIG2_PAGE2, decode: [1, 0], arrayParms: true},
        ]) {
            const page = doc.addPage([64, 32]);
            const dpDictRef = context.register(context.obj({JBIG2Globals: globalsRef}));
            const maskDict = context.obj({
                Type: PDFName.of('XObject'),
                Subtype: PDFName.of('Image'),
                Width: PDFNumber.of(64),
                Height: PDFNumber.of(32),
                ColorSpace: PDFName.of('DeviceGray'),
                BitsPerComponent: PDFNumber.of(1),
                Filter: spec.arrayParms ? [PDFName.of('JBIG2Decode')] : PDFName.of('JBIG2Decode'),
                DecodeParms: spec.arrayParms ? [dpDictRef] : dpDictRef,
                Decode: spec.decode,
            });
            const maskRef = context.register(PDFRawStream.of(maskDict, spec.maskBytes));
            const fgRef = context.register(
                PDFRawStream.of(
                    context.obj({
                        Type: PDFName.of('XObject'),
                        Subtype: PDFName.of('Image'),
                        Width: PDFNumber.of(64),
                        Height: PDFNumber.of(32),
                        ColorSpace: PDFName.of('DeviceRGB'),
                        BitsPerComponent: PDFNumber.of(8),
                        Filter: PDFName.of('JPXDecode'),
                        SMask: maskRef,
                    }),
                    REAL_JP2_16X24_BG2,
                ),
            );
            const bgRef = context.register(
                PDFRawStream.of(
                    context.obj({
                        Type: PDFName.of('XObject'),
                        Subtype: PDFName.of('Image'),
                        Width: PDFNumber.of(16),
                        Height: PDFNumber.of(8),
                        ColorSpace: PDFName.of('DeviceRGB'),
                        BitsPerComponent: PDFNumber.of(8),
                    }),
                    Buffer.alloc(16 * 8 * 3, 240),
                ),
            );
            page.node.set(PDFName.of('Resources'), context.obj({XObject: context.obj({Bg: bgRef, Fg: fgRef})}));
            page.node.set(PDFName.of('Contents'), context.register(context.stream('q 64 0 0 32 0 0 cm /Bg Do /Fg Do Q\n')));
            pagesMeta.push({
                pageNumber: spec.pageNumber,
                maskObjNum: maskRef.objectNumber,
                fgObjNum: fgRef.objectNumber,
                maskLen: spec.maskBytes.byteLength,
            });
        }

        const pdfPath = join(scratch, 'real-shared-jbig2-globals.pdf');
        await writeFile(pdfPath, await doc.save({useObjectStreams: false}));

        for (const m of pagesMeta) {
            // I2 must return unsupported: jbig2-globals and write NO file.
            const i2Out = join(scratch, `i2-globals-p${String(m.pageNumber)}.jb2e`);
            const i2Res = executeDesktopPageOpsCommand(wasmRunner, [
                'extract-mrc-layer',
                '--input',
                pdfPath,
                '--output',
                i2Out,
                '--request-json',
                JSON.stringify({
                    pageNumber: m.pageNumber,
                    role: 'selectionMask',
                    objectNumber: m.maskObjNum,
                    generationNumber: 0,
                    expectedFilter: 'JBIG2Decode',
                    expectedWidthPx: 64,
                    expectedHeightPx: 32,
                    expectedBitsPerComponent: 1,
                    expectedStreamLength: m.maskLen,
                    parentObjectNumber: m.fgObjNum,
                    parentGenerationNumber: 0,
                }),
            ]);
            expect(JSON.parse(i2Res.stdout)).toEqual({status: 'unsupported', reason: 'jbig2-globals'});
            expect(existsSync(i2Out)).toBe(false);

            // I3 tuple mode must return unsupported: jbig2-globals and write NO files.
            const bgOut = join(scratch, `i3-globals-p${String(m.pageNumber)}-bg.png`);
            const fgOut = join(scratch, `i3-globals-p${String(m.pageNumber)}-fg.jp2`);
            const maskOut = join(scratch, `i3-globals-p${String(m.pageNumber)}-mask.png`);
            const i3Res = executeDesktopPageOpsCommand(wasmRunner, [
                'extract-mrc-decoded',
                '--input',
                pdfPath,
                '--page',
                String(m.pageNumber),
                '--background-output',
                bgOut,
                '--foreground-output',
                fgOut,
                '--selection-mask-output',
                maskOut,
            ]);
            expect(JSON.parse(i3Res.stdout)).toEqual({status: 'unsupported', reason: 'jbig2-globals'});
            expect(existsSync(bgOut)).toBe(false);
            expect(existsSync(fgOut)).toBe(false);
            expect(existsSync(maskOut)).toBe(false);
        }
    });

    it('runs Operation 47 (render-scan-cleanup-raster) on wrapped 16x24 JP2 backgrounds with compatibility: exact and 0/1,152 channel diffs vs pdftoppm -r 72', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        for (const [label, jp2Bytes] of [
            ['jpx1', REAL_JP2_16X24_BG1],
            ['jpx2', REAL_JP2_16X24_BG2],
        ] as const) {
            const jp2Path = join(scratch, `${label}.jp2`);
            const wrapperPath = join(scratch, `${label}.pdf`);
            await writeFile(jp2Path, jp2Bytes);
            await wrapJp2FilesIntoPdf([jp2Path], wrapperPath, 16, 24);

            const wasmPpmPath = join(scratch, `${label}-op47.ppm`);
            const op47Res = executeDesktopPageOpsCommand(wasmRunner, [
                'render-scan-cleanup-raster',
                '--input',
                wrapperPath,
                '--output',
                wasmPpmPath,
                '--request-json',
                JSON.stringify({
                    pageNumber: 1,
                    dpi: 72,
                    renderBox: 'cropBox',
                    includeAnnotations: false,
                    maxPixels: 384,
                }),
            ]);
            const report = JSON.parse(op47Res.stdout) as {
                status: string;
                format: string;
                width: number;
                height: number;
                compatibility: string;
                byteLength: number;
            };
            expect(report.status, label).toBe('rendered');
            expect(report.format, label).toBe('ppm');
            expect(report.width, label).toBe(16);
            expect(report.height, label).toBe(24);
            expect(report.compatibility, label).toBe('exact');

            const wasmPpmBytes = await readFile(wasmPpmPath);
            expect(wasmPpmBytes.byteLength).toBe(report.byteLength);
            const parsedWasm = parseBinaryPpm(wasmPpmBytes);
            expect(parsedWasm.width).toBe(16);
            expect(parsedWasm.height).toBe(24);
            expect(parsedWasm.pixels.byteLength).toBe(1152);

            {
                const oraclePrefix = join(scratch, `${label}-oracle`);
                await execFileAsync(ORACLE_PDFTOPPM, ['-singlefile', '-r', '72', wrapperPath, oraclePrefix]);
                const oraclePpm = parseBinaryPpm(await readFile(`${oraclePrefix}.ppm`));
                expect(oraclePpm.pixels.byteLength).toBe(1152);
                let diffs = 0;
                for (let i = 0; i < 1152; i += 1) {
                    if (parsedWasm.pixels[i] !== oraclePpm.pixels[i]) {
                        diffs += 1;
                    }
                }
                expect(diffs, `${label} channel diffs vs pdftoppm -r 72`).toBe(0);
            }
        }
    });

    it('never deletes pre-existing unowned staging files on unsupported or EEXIST in extract-mrc-decoded tuple and single-layer modes (S1 R2)', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        // 1. Plain PDF with no MRC layers -> Op 48 returns `unsupported` with 0 writes.
        const plainDoc = await PDFDocument.create();
        plainDoc.addPage([144, 216]);
        const plainPdfPath = join(scratch, 'no-mrc.pdf');
        await writeFile(plainPdfPath, await plainDoc.save({useObjectStreams: false}));

        const sentinelBg = join(scratch, 'preexisting-stage-bg.dat');
        const sentinelFg = join(scratch, 'preexisting-stage-fg.dat');
        const sentinelMask = join(scratch, 'preexisting-stage-mask.dat');
        const sentinelSingle = join(scratch, 'preexisting-stage-single.dat');
        await writeFile(sentinelBg, 'unowned-bg-sentinel', 'utf8');
        await writeFile(sentinelFg, 'unowned-fg-sentinel', 'utf8');
        await writeFile(sentinelMask, 'unowned-mask-sentinel', 'utf8');
        await writeFile(sentinelSingle, 'unowned-single-sentinel', 'utf8');

        const tupleRes = executeDesktopPageOpsCommand(
            wasmRunner,
            [
                'extract-mrc-decoded',
                '--input',
                plainPdfPath,
                '--page',
                '1',
                '--background-output',
                join(scratch, 'dest-bg.png'),
                '--foreground-output',
                join(scratch, 'dest-fg.jp2'),
                '--selection-mask-output',
                join(scratch, 'dest-mask.png'),
            ],
            {stagedOutputPaths: [sentinelBg, sentinelFg, sentinelMask]},
        );
        expect(JSON.parse(tupleRes.stdout)).toMatchObject({status: 'unsupported'});
        expect(await readFile(sentinelBg, 'utf8')).toBe('unowned-bg-sentinel');
        expect(await readFile(sentinelFg, 'utf8')).toBe('unowned-fg-sentinel');
        expect(await readFile(sentinelMask, 'utf8')).toBe('unowned-mask-sentinel');

        const singleRes = executeDesktopPageOpsCommand(
            wasmRunner,
            [
                'extract-mrc-decoded',
                '--input',
                plainPdfPath,
                '--output',
                join(scratch, 'dest-single.png'),
                '--request-json',
                JSON.stringify({pageNumber: 1, layer: 'selectionMask'}),
            ],
            {stagedOutputPath: sentinelSingle},
        );
        expect(JSON.parse(singleRes.stdout)).toMatchObject({status: 'unsupported'});
        expect(await readFile(sentinelSingle, 'utf8')).toBe('unowned-single-sentinel');

        // 2. Valid MRC PDF where a pre-existing staging path triggers O_EXCL failure:
        // must fail cleanly without unlinking the pre-existing file while cleaning up any partial we created.
        const mrcDoc = await PDFDocument.create();
        const mrcContext = mrcDoc.context;
        const mrcPage = mrcDoc.addPage([16, 24]);
        const maskRef = mrcContext.register(
            PDFRawStream.of(
                mrcContext.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(16),
                    Height: PDFNumber.of(24),
                    ColorSpace: PDFName.of('DeviceGray'),
                    BitsPerComponent: PDFNumber.of(1),
                }),
                Buffer.alloc(48, 0xaa),
            ),
        );
        const fgRef = mrcContext.register(
            PDFRawStream.of(
                mrcContext.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(16),
                    Height: PDFNumber.of(24),
                    ColorSpace: PDFName.of('DeviceRGB'),
                    BitsPerComponent: PDFNumber.of(8),
                    Filter: PDFName.of('JPXDecode'),
                    SMask: maskRef,
                }),
                REAL_JP2_16X24_BG2,
            ),
        );
        const bgRef = mrcContext.register(
            PDFRawStream.of(
                mrcContext.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(16),
                    Height: PDFNumber.of(24),
                    ColorSpace: PDFName.of('DeviceRGB'),
                    BitsPerComponent: PDFNumber.of(8),
                    Filter: PDFName.of('JPXDecode'),
                }),
                REAL_JP2_16X24_BG1,
            ),
        );
        mrcPage.node.set(PDFName.of('Resources'), mrcContext.obj({XObject: mrcContext.obj({Bg: bgRef, Fg: fgRef})}));
        mrcPage.node.set(PDFName.of('Contents'), mrcContext.register(mrcContext.stream('q 16 0 0 24 0 0 cm /Bg Do /Fg Do Q\n')));
        const validMrcPath = join(scratch, 'valid-mrc-s1.pdf');
        await writeFile(validMrcPath, await mrcDoc.save({useObjectStreams: false}));

        const freshMaskStage = join(scratch, 'fresh-mask-stage.part');
        const freshBgStage = join(scratch, 'fresh-bg-stage.part');
        expect(() =>
            executeDesktopPageOpsCommand(
                wasmRunner,
                [
                    'extract-mrc-decoded',
                    '--input',
                    validMrcPath,
                    '--page',
                    '1',
                    '--background-output',
                    join(scratch, 'mrc-dest-bg.png'),
                    '--foreground-output',
                    join(scratch, 'mrc-dest-fg.jp2'),
                    '--selection-mask-output',
                    join(scratch, 'mrc-dest-mask.png'),
                ],
                // Layer 1 (selectionMask) creates freshMaskStage; layer 2 (foreground) collides with sentinelFg!
                {stagedOutputPaths: [freshBgStage, sentinelFg, freshMaskStage]},
            ),
        ).toThrow();
        expect(await readFile(sentinelFg, 'utf8')).toBe('unowned-fg-sentinel');
        expect(existsSync(freshMaskStage)).toBe(false);
        expect(existsSync(freshBgStage)).toBe(false);

        expect(() =>
            executeDesktopPageOpsCommand(
                wasmRunner,
                [
                    'extract-mrc-decoded',
                    '--input',
                    validMrcPath,
                    '--output',
                    join(scratch, 'mrc-dest-single.png'),
                    '--request-json',
                    JSON.stringify({pageNumber: 1, layer: 'selectionMask'}),
                ],
                {stagedOutputPath: sentinelSingle},
            ),
        ).toThrow();
        expect(await readFile(sentinelSingle, 'utf8')).toBe('unowned-single-sentinel');
    });

    it('P2-14 Gate 2: matches OCR physical DPI and Image Export pixel dimensions vs external pdfimages oracle across non-unit UserUnit fixtures', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const cases = [
            {userUnit: 1, widthPt: 288, heightPt: 432, imgW: 1200, imgH: 1800, expectedRawDpi: 300, expectedPhysicalDpi: 300},
            {userUnit: 2, widthPt: 144, heightPt: 216, imgW: 1200, imgH: 1800, expectedRawDpi: 600, expectedPhysicalDpi: 300},
            {userUnit: 2.5, widthPt: 144, heightPt: 216, imgW: 600, imgH: 900, expectedRawDpi: 300, expectedPhysicalDpi: 120},
            {userUnit: 3, widthPt: 96, heightPt: 144, imgW: 600, imgH: 900, expectedRawDpi: 450, expectedPhysicalDpi: 150},
        ] as const;

        const doc = await PDFDocument.create();
        for (const c of cases) {
            addPlainImagePage(doc, c.widthPt, c.heightPt, c.imgW, c.imgH);
            if (c.userUnit !== 1) {
                doc.getPage(doc.getPageCount() - 1).node.set(PDFName.of('UserUnit'), PDFNumber.of(c.userUnit));
            }
        }
        const pdfPath = join(scratch, 'user-unit-parity.pdf');
        await writeFile(pdfPath, await doc.save({useObjectStreams: false}));

        const i1Calls: Array<{command: string; args: string[]}> = [];
        const i1Result = await detectSourceDpiDetails(
            pdfPath,
            () => undefined,
            undefined,
            undefined,
            undefined,
            createDirectWasmAndNativeRunner(wasmRunner, WASM_PATH!, i1Calls),
            {pdfPageOpsBinary: WASM_PATH!},
        );
        const {stdout: oracleStdout} = await execFileAsync(ORACLE_PDFIMAGES, ['-list', pdfPath]);
        const oracleResult = parseExternalPdfImagesListOutput(oracleStdout);

        for (const [idx, c] of cases.entries()) {
            const pageNumber = idx + 1;
            const i1Page = await i1Result.getPageRaster(pageNumber);
            const oraclePage = await oracleResult.getPageRaster(pageNumber);
            expect(i1Page).toEqual(oraclePage);
            expect(i1Page?.dpi).toBe(c.expectedRawDpi);
            const physicalDpi = scalePdfSourceDpiForUserUnit(i1Page!.dpi, c.userUnit);
            expect(physicalDpi).toBe(c.expectedPhysicalDpi);
            // Export dimensions: physical inches * physical DPI must equal the exact pixel grid.
            const exportWidthPx = Math.round(((c.widthPt * c.userUnit) / 72) * physicalDpi);
            const exportHeightPx = Math.round(((c.heightPt * c.userUnit) / 72) * physicalDpi);
            expect(exportWidthPx).toBe(c.imgW);
            expect(exportHeightPx).toBe(c.imgH);
        }
    });

    it('P2-14 Gate 5: handles D23 encrypted PDFs across R2-R6, required password, sparse >512 MiB, truncated input, cancel mid-decrypt, and source replacement with distinct typed outcomes', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);
        const directRunner = createDirectWasmAndNativeRunner(wasmRunner, WASM_PATH!, []);

        const plainDoc = await PDFDocument.create();
        addPlainImagePage(plainDoc, 288, 432, 1200, 1800);
        addPlainImagePage(plainDoc, 288, 432, 1200, 1800);
        const plainPath = join(scratch, 'plain-base.pdf');
        await writeFile(plainPath, await plainDoc.save({useObjectStreams: false}));

        // 1. Empty-password encrypted revisions R2, R3, R4, R6 (and R5 if qpdf supports --force-R5):
        //    decrypt-empty-password runs AT MOST ONCE per job across multiple batches and disposes cleanly.
        const revisionSpecs: ReadonlyArray<{label: string; expectedRev: 2 | 3 | 4 | 5 | 6}> = [
            {label: 'R2', expectedRev: 2},
            {label: 'R3', expectedRev: 3},
            {label: 'R4', expectedRev: 4},
            {label: 'R5', expectedRev: 5},
            {label: 'R6', expectedRev: 6},
        ];

        for (const spec of revisionSpecs) {
            const encPath = join(scratch, `enc-empty-${spec.label}.pdf`);
            try {
                await runDesktopQpdfWasm({
                    command: 'fixture-encrypt',
                    userPassword: '',
                    ownerPassword: 'owner',
                    revision: spec.expectedRev,
                    inputPath: plainPath,
                    outputPath: encPath,
                });
            } catch (qpdfError) {
                if (spec.label === 'R5') {
                    // Skip only if the bundled qpdf build removed deprecated R5 writer support.
                    continue;
                }
                throw qpdfError;
            }
            let decryptCalls = 0;
            let stagedDir = '';
            const scope = createPdfJobDecryptScope({
                sourcePath: encPath,
                scratchRoot: scratch,
                ownerId: `gate5-${spec.label}`,
                pageOpsBinaryPath: WASM_PATH!,
                createDerivedView: async (opts) => {
                    decryptCalls += 1;
                    const view = await createPdfDerivedView(opts);
                    stagedDir = view.stageDir;
                    return view;
                },
            });
            try {
                const batch1 = await detectElectronSourceDpiDetails(
                    encPath,
                    () => undefined,
                    undefined,
                    [1],
                    undefined,
                    directRunner,
                    undefined,
                    {
                        decryptScope: scope,
                        pdfPageOpsBinary: WASM_PATH!,
                    },
                );
                const batch2 = await detectElectronSourceDpiDetails(
                    encPath,
                    () => undefined,
                    undefined,
                    [2],
                    undefined,
                    directRunner,
                    undefined,
                    {
                        decryptScope: scope,
                        pdfPageOpsBinary: WASM_PATH!,
                    },
                );
                expect(decryptCalls, `${spec.label}: decrypt ONCE per job`).toBe(1);
                expect(batch1.encryptedOutcome, `${spec.label} batch1`).toEqual({
                    kind: 'decrypted',
                    encryptionRevision: spec.expectedRev,
                });
                expect(batch2.encryptedOutcome, `${spec.label} batch2`).toEqual({
                    kind: 'decrypted',
                    encryptionRevision: spec.expectedRev,
                });
                expect((await batch1.getPageRaster(1))?.dpi).toBe(300);
                expect((await batch2.getPageRaster(2))?.dpi).toBe(300);
            } finally {
                await scope.dispose();
            }
            expect(existsSync(stagedDir)).toBe(false);
        }

        // 2. Required (non-empty) user password -> typed `needs-password`, incomplete inventory, never retried per page!
        const protectedPath = join(scratch, 'enc-password-required.pdf');
        await runDesktopQpdfWasm({
            command: 'fixture-encrypt',
            userPassword: 'user-secret',
            ownerPassword: 'owner-secret',
            revision: 6,
            inputPath: plainPath,
            outputPath: protectedPath,
        });
        {
            let decryptCalls = 0;
            const scope = createPdfJobDecryptScope({
                sourcePath: protectedPath,
                scratchRoot: scratch,
                ownerId: 'gate5-needs-password',
                pageOpsBinaryPath: WASM_PATH!,
                createDerivedView: async (opts) => {
                    decryptCalls += 1;
                    return createPdfDerivedView(opts);
                },
            });
            try {
                const r1 = await detectElectronSourceDpiDetails(
                    protectedPath,
                    () => undefined,
                    undefined,
                    [1],
                    undefined,
                    directRunner,
                    undefined,
                    {
                        decryptScope: scope,
                        pdfPageOpsBinary: WASM_PATH!,
                    },
                );
                const r2 = await detectElectronSourceDpiDetails(
                    protectedPath,
                    () => undefined,
                    undefined,
                    [2],
                    undefined,
                    directRunner,
                    undefined,
                    {
                        decryptScope: scope,
                        pdfPageOpsBinary: WASM_PATH!,
                    },
                );
                expect(decryptCalls).toBe(1);
                expect(r1.detected).toBe(false);
                expect(r1.compactLayeredPageCountComplete).toBe(false);
                expect(r1.encryptedOutcome?.kind).toBe('needs-password');
                expect(r2.encryptedOutcome?.kind).toBe('needs-password');
            } finally {
                await scope.dispose();
            }
        }

        // 3. Sparse >512 MiB encrypted PDF (valid xref + /Encrypt trailer at EOF past 512 MiB) -> typed `too-large` without creating a stage!
        const r6EmptyPath = join(scratch, 'enc-empty-R6.pdf');
        const sparse512Path = join(scratch, 'enc-sparse-over-512mib.pdf');
        {
            const head = Buffer.from('%PDF-1.7\n%\xe2\xe3\xcf\xd3\n', 'binary');
            const tailBase = 536_870_912; // 512 MiB
            const parts: Buffer[] = [];
            const offsets: number[] = [];
            let cursor = 0;
            const pushObj = (text: string) => {
                offsets.push(tailBase + cursor);
                const buf = Buffer.from(text, 'ascii');
                parts.push(buf);
                cursor += buf.byteLength;
            };
            pushObj('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n');
            pushObj('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 288 432] >>\nendobj\n');
            pushObj('3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << >> >>\nendobj\n');
            pushObj('4 0 obj\n<< /Filter /Standard /V 5 /R 6 /Length 256 /P -1028 /O <00> /U <00> >>\nendobj\n');
            const xrefOffset = tailBase + cursor;
            const xref = Buffer.from(
                `xref\n0 ${String(offsets.length + 1)}\n0000000000 65535 f \n${offsets
                    .map((off) => `${String(off).padStart(10, '0')} 00000 n \n`)
                    .join(
                        '',
                    )}trailer\n<< /Size ${String(offsets.length + 1)} /Root 1 0 R /Encrypt 4 0 R >>\nstartxref\n${String(xrefOffset)}\n%%EOF\n`,
                'ascii',
            );
            parts.push(xref);
            const tail = Buffer.concat(parts);
            const handle = await open(sparse512Path, 'w');
            try {
                await handle.write(head, 0, head.byteLength, 0);
                await handle.write(tail, 0, tail.byteLength, tailBase);
            } finally {
                await handle.close();
            }
            expect((await stat(sparse512Path)).size).toBeGreaterThan(536_870_912);
            const res = await detectElectronSourceDpiDetails(
                sparse512Path,
                () => undefined,
                undefined,
                [1],
                undefined,
                directRunner,
                undefined,
                {
                    scratchRoot: scratch,
                    pdfPageOpsBinary: WASM_PATH!,
                },
            );
            expect(res.detected).toBe(false);
            expect(res.compactLayeredPageCountComplete).toBe(false);
            expect(res.encryptedOutcome?.kind).toBe('too-large');
        }

        // 4. Truncated encrypted input -> distinct typed `truncated` outcome!
        const truncatedPath = join(scratch, 'enc-truncated.pdf');
        {
            const encBytes = await readFile(r6EmptyPath);
            await writeFile(truncatedPath, encBytes.subarray(0, Math.floor(encBytes.byteLength / 2)));
            const res = await detectElectronSourceDpiDetails(
                truncatedPath,
                () => undefined,
                undefined,
                [1],
                undefined,
                directRunner,
                undefined,
                {
                    scratchRoot: scratch,
                    pdfPageOpsBinary: WASM_PATH!,
                },
            );
            expect(res.detected).toBe(false);
            expect(res.compactLayeredPageCountComplete).toBe(false);
            expect(res.encryptedOutcome?.kind).toBe('truncated');
        }

        // 5. Cancel mid-decrypt -> distinct typed `canceled` outcome (AbortError propagates)!
        {
            const controller = new AbortController();
            const scope = createPdfJobDecryptScope({
                sourcePath: r6EmptyPath,
                scratchRoot: scratch,
                ownerId: 'gate5-cancel-mid-decrypt',
                pageOpsBinaryPath: WASM_PATH!,
                createDerivedView: async (opts) => {
                    controller.abort(new DOMException('canceled mid-decrypt', 'AbortError'));
                    return createPdfDerivedView(opts);
                },
            });
            try {
                await expect(
                    detectElectronSourceDpiDetails(
                        r6EmptyPath,
                        () => undefined,
                        controller.signal,
                        [1],
                        undefined,
                        directRunner,
                        undefined,
                        {decryptScope: scope, pdfPageOpsBinary: WASM_PATH!},
                    ),
                ).rejects.toMatchObject({name: 'AbortError'});
                expect(scope.outcome.kind).toBe('canceled');
            } finally {
                await scope.dispose();
            }
        }

        // 6. Changed source during a batch -> distinct typed `source-replaced` (`PdfDerivedViewError('SOURCE_REPLACED')`)!
        {
            const mutablePath = join(scratch, 'enc-mutable-batch.pdf');
            await writeFile(mutablePath, await readFile(r6EmptyPath));
            const scope = createPdfJobDecryptScope({
                sourcePath: mutablePath,
                scratchRoot: scratch,
                ownerId: 'gate5-source-replaced',
                pageOpsBinaryPath: WASM_PATH!,
            });
            try {
                const batch1 = await detectElectronSourceDpiDetails(
                    mutablePath,
                    () => undefined,
                    undefined,
                    [1],
                    undefined,
                    directRunner,
                    undefined,
                    {decryptScope: scope, pdfPageOpsBinary: WASM_PATH!},
                );
                expect(batch1.encryptedOutcome?.kind).toBe('decrypted');

                // Replace the source PDF on disk between batch 1 and batch 2!
                const modified = Buffer.concat([await readFile(mutablePath), Buffer.from('\n% changed\n', 'ascii')]);
                await writeFile(mutablePath, modified);

                await expect(
                    detectElectronSourceDpiDetails(mutablePath, () => undefined, undefined, [2], undefined, directRunner, undefined, {
                        decryptScope: scope,
                        pdfPageOpsBinary: WASM_PATH!,
                    }),
                ).rejects.toSatisfy((error: unknown) => error instanceof PdfDerivedViewError && error.code === 'SOURCE_REPLACED');
                expect(scope.outcome.kind).toBe('source-replaced');
            } finally {
                await scope.dispose();
            }
        }
    });

    it('P2-14 R1 regressions: OCR path setup needs no Poppler, concurrent encrypted reads share one view, mid-read source replacement rejects, and unproven I1 close escapes (S1/S3/S4/S5)', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);
        const directRunner = createDirectWasmAndNativeRunner(wasmRunner, WASM_PATH!, []);

        // S1: resolveOcrPipelinePaths() does not invoke Poppler resolver or carry pdftoppm/pdfimages fields.
        const ocrPaths = resolveOcrPipelinePaths();
        expect('pdftoppmBinary' in ocrPaths).toBe(false);
        expect('pdfimagesBinary' in ocrPaths).toBe(false);

        // Build an R6 empty-password encrypted PDF for S3 & S4.
        const plainDoc = await PDFDocument.create();
        addPlainImagePage(plainDoc, 288, 432, 1200, 1800);
        addPlainImagePage(plainDoc, 288, 432, 1200, 1800);
        const plainPath = join(scratch, 'r1-plain.pdf');
        await writeFile(plainPath, await plainDoc.save({useObjectStreams: false}));
        const encPath = join(scratch, 'r1-enc.pdf');
        await runDesktopQpdfWasm({
            command: 'fixture-encrypt',
            userPassword: '',
            ownerPassword: 'owner',
            revision: 6,
            inputPath: plainPath,
            outputPath: encPath,
        });

        // S3: Two concurrent encrypted reads on one scope call createDerivedView AT MOST ONCE.
        {
            let decryptCalls = 0;
            const scope = createPdfJobDecryptScope({
                sourcePath: encPath,
                scratchRoot: scratch,
                ownerId: 'r1-s3-concurrent',
                pageOpsBinaryPath: WASM_PATH!,
                createDerivedView: async (opts) => {
                    decryptCalls += 1;
                    return createPdfDerivedView(opts);
                },
            });
            try {
                const [r1, r2] = await Promise.all([
                    detectElectronSourceDpiDetails(encPath, () => undefined, undefined, [1], undefined, directRunner, undefined, {
                        decryptScope: scope,
                        pdfPageOpsBinary: WASM_PATH!,
                    }),
                    detectElectronSourceDpiDetails(encPath, () => undefined, undefined, [2], undefined, directRunner, undefined, {
                        decryptScope: scope,
                        pdfPageOpsBinary: WASM_PATH!,
                    }),
                ]);
                expect(decryptCalls).toBe(1);
                expect(r1.encryptedOutcome?.kind).toBe('decrypted');
                expect(r2.encryptedOutcome?.kind).toBe('decrypted');
            } finally {
                await scope.dispose();
            }
        }

        // S4: Replacing the original encrypted source DURING the derived-view read rejects with SOURCE_REPLACED.
        {
            const mutableEncPath = join(scratch, 'r1-s4-mutable-enc.pdf');
            await writeFile(mutableEncPath, await readFile(encPath));
            const scope = createPdfJobDecryptScope({
                sourcePath: mutableEncPath,
                scratchRoot: scratch,
                ownerId: 'r1-s4-mid-read',
                pageOpsBinaryPath: WASM_PATH!,
            });
            try {
                // Stage the derived view first via batch 1, then replace the original DURING batch 2's derived-view read.
                const batch1 = await detectElectronSourceDpiDetails(
                    mutableEncPath,
                    () => undefined,
                    undefined,
                    [1],
                    undefined,
                    directRunner,
                    undefined,
                    {decryptScope: scope, pdfPageOpsBinary: WASM_PATH!},
                );
                expect(batch1.encryptedOutcome?.kind).toBe('decrypted');
                await expect(
                    scope.run(async (effectivePath) => {
                        expect(effectivePath).not.toBe(mutableEncPath);
                        await writeFile(mutableEncPath, Buffer.concat([await readFile(mutableEncPath), Buffer.from('\n% mutated\n')]));
                        return 'stale-success';
                    }),
                ).rejects.toSatisfy((error: unknown) => error instanceof PdfDerivedViewError && error.code === 'SOURCE_REPLACED');
                expect(scope.outcome.kind).toBe('source-replaced');
            } finally {
                await scope.dispose();
            }
        }

        // S5: Unproven worker termination during I1 `--close-session` escapes instead of being swallowed.
        {
            const failingCloseRunner: TScanCleanupRunCommand = async (command, args, opts) => {
                if (args[0] === 'inspect-scan-cleanup-pdf' && args.includes('--close-session')) {
                    throw markUnprovenNativeTermination(new Error('I1 close worker hung'), 'i1 close unproven');
                }
                return directRunner(command, args, opts);
            };
            await expect(
                detectSourceDpiDetails(plainPath, () => undefined, undefined, [1], undefined, failingCloseRunner, {
                    pdfPageOpsBinary: WASM_PATH!,
                }),
            ).rejects.toThrow('I1 close worker hung');
        }
    });
});
