import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, open, readdir, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {promisify} from 'node:util';
import {decode as decodePng} from 'fast-png';
import {PDFDocument, PDFName, PDFNumber, PDFOperator, PDFOperatorNames, PDFRawStream} from 'pdf-lib';
import {afterEach, describe, expect, it} from 'vitest';
import {createPdfPageOpsWasmRunner, loadPdfPageOpsWasmModule, resolvePdfPageOpsWasmPath} from '@node-runtime/pdfPageOpsWasmRunner';
import {executeDesktopPageOpsCommand} from '@node-runtime/pdfPageOpsLegacyArgv';
import {assertPdfPageOpsRasterCapabilities} from '@node-runtime/pdfPageOpsRasterCapabilities';
import {detectSourceDpiDetails} from '@evb/scan-cleanup/core/sourceDpiDetection';
import {reduceScanCleanupRasterRows, toScanCleanupPageRasterSource} from '@evb/scan-cleanup/core/sourceRasterFacts';
import {extractPdfMrcLayers, extractPdfMrcLayersBatch} from '@evb/scan-cleanup/adapters/extractPdfMrcLayers';
import {createPdfJobDecryptScope, detectSourceDpiDetails as detectElectronSourceDpiDetails} from '@electron/pdf/sourceDpiDetection';
import {createPdfDerivedView, PdfDerivedViewError} from '@electron/pdf/pdfDerivedView';
import {resolveDesktopQpdfPath, runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {resolveHostImageCombineWasmPath} from '@electron/image/tryCreatePdfWithNativeImageCombiner';
import {runPdfImageCombineHostInWorker} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {resolveScanCleanupSingleWasmPath, runScanCleanupEngineManifest} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import {resolveOcrPipelinePaths} from '@electron/features/ocr/main/paths';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {SCAN_CLEANUP_HOST_RASTER_SENTINEL} from '@evb/scan-cleanup/core/types';
import {resolveScanCleanupCompactSourceBudget} from '@evb/scan-cleanup/core/policy/scanCleanupRepresentationPolicy';
import {runScanCleanupConversion} from '@evb/scan-cleanup/core/runScanCleanupConversion';
import {ScanCleanupStreamingEvidenceError} from '@evb/scan-cleanup/core/errors';
import {createArrayBackedPdfPageSizeStore} from '@evb/scan-cleanup/core/createArrayBackedPdfPageSizeStore';
import type {IPdfPageSize} from '@evb/scan-cleanup/core/pdfPageSizes';
import {requirePageNumber} from '@contracts/pageNumbers';
import {scalePdfSourceDpiForUserUnit} from '@pdf-core/popplerPageGeometry';
import {createProductEnvWithoutPopplerOracle, resolveExternalPdfOracle} from '../../helpers/externalPdfOracle';
import type {IScanCleanupOptions} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {IScanCleanupRuntimePolicy} from '@contracts/resourcePolicies';
import type {IRunScanCleanupPipelineDependencies, TScanCleanupRunCommand} from '@evb/scan-cleanup/core/types';

const execFileAsync = promisify(execFile);

const ORACLE_PDFIMAGES = resolveExternalPdfOracle('pdfimages');
const ORACLE_PDFTOPPM = resolveExternalPdfOracle('pdftoppm');
const WASM_PATH = resolvePdfPageOpsWasmPath();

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

    it('inspects and extracts from a real >4 GiB sparse PDF on disk via Node WASM host-file streaming', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const sparsePath = join(scratch, 'sparse-over-4gib.pdf');
        const header = Buffer.from('%PDF-1.7\n%\xe2\xe3\xcf\xd3\n', 'binary');
        const tailBase = 0x1_0000_1000; // 4 GiB + 4 KiB
        const payload = makeSyntheticJpxPayload('OVER-4GIB-STREAM');
        const parts: Buffer[] = [];
        const offsets: number[] = [];
        let cursor = 0;
        const pushObj = (buf: Buffer) => {
            offsets.push(tailBase + cursor);
            parts.push(buf);
            cursor += buf.byteLength;
        };
        pushObj(Buffer.from('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n', 'ascii'));
        pushObj(Buffer.from('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n', 'ascii'));
        pushObj(
            Buffer.from(
                '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 216] /Resources << /XObject << /Im 4 0 R >> >> /Contents 5 0 R >>\nendobj\n',
                'ascii',
            ),
        );
        pushObj(
            Buffer.concat([
                Buffer.from(
                    `4 0 obj\n<< /Type /XObject /Subtype /Image /Width 600 /Height 900 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode /Length ${String(payload.byteLength)} >>\nstream\n`,
                    'ascii',
                ),
                payload,
                Buffer.from('\nendstream\nendobj\n', 'ascii'),
            ]),
        );
        const content = Buffer.from('q 144 0 0 216 0 0 cm /Im Do Q', 'ascii');
        pushObj(
            Buffer.concat([
                Buffer.from(`5 0 obj\n<< /Length ${String(content.byteLength)} >>\nstream\n`, 'ascii'),
                content,
                Buffer.from('\nendstream\nendobj\n', 'ascii'),
            ]),
        );
        const xrefOffset = tailBase + cursor;
        const xrefLines = [
            'xref',
            '0 6',
            '0000000000 65535 f ',
            ...offsets.map((offset) => `${String(offset).padStart(10, '0')} 00000 n `),
            'trailer',
            '<< /Size 6 /Root 1 0 R >>',
            'startxref',
            String(xrefOffset),
            '%%EOF\n',
        ].join('\n');
        parts.push(Buffer.from(xrefLines, 'ascii'));
        const tailBuffer = Buffer.concat(parts);

        const fh = await open(sparsePath, 'w');
        try {
            await fh.write(header, 0, header.byteLength, 0);
            await fh.write(tailBuffer, 0, tailBuffer.byteLength, tailBase);
        } finally {
            await fh.close();
        }

        // Run I1 over the >4 GiB sparse file via Node WASM host-file streaming!
        const inspectedRaw = executeDesktopPageOpsCommand(wasmRunner, ['inspect-scan-cleanup-pdf', '--input', sparsePath, '--pages', '1']);
        const inspected = JSON.parse(inspectedRaw.stdout) as {
            pageCount: number;
            pages: Array<{
                pageNumber: number;
                rasterInventoryComplete: boolean;
                rasterUses: Array<{
                    widthPx: number;
                    heightPx: number;
                    xPpi: number;
                    yPpi: number;
                    actualObjectNumber: number;
                    streamLength: number;
                }>;
            }>;
        };
        expect(inspected.pageCount).toBe(1);
        expect(inspected.pages[0]?.rasterInventoryComplete).toBe(true);
        expect(inspected.pages[0]?.rasterUses[0]).toMatchObject({
            widthPx: 600,
            heightPx: 900,
            xPpi: 300,
            yPpi: 300,
            actualObjectNumber: 4,
            streamLength: payload.byteLength,
        });

        // Run I2 extraction from >4 GiB offset!
        const extractedPath = join(scratch, 'extracted-4gib.jp2');
        const extractedRaw = executeDesktopPageOpsCommand(wasmRunner, [
            'extract-mrc-layer',
            '--input',
            sparsePath,
            '--output',
            extractedPath,
            '--request-json',
            JSON.stringify({
                pageNumber: 1,
                role: 'foreground',
                objectNumber: 4,
                generationNumber: 0,
                expectedFilter: 'JPXDecode',
                expectedWidthPx: 600,
                expectedHeightPx: 900,
                expectedBitsPerComponent: 8,
                expectedStreamLength: payload.byteLength,
            }),
        ]);
        const report = JSON.parse(extractedRaw.stdout) as {byteLength: number};
        expect(report.byteLength).toBe(payload.byteLength);
        expect(sha256Hex(await readFile(extractedPath))).toBe(sha256Hex(payload));
    });

    it('runs I1 WASM compact-majority detection in desktop conversion when pdfimages is absent and full-page geometry is present, and preserves incomplete coverage when both are absent (S2)', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        // Build a 2-page compact-majority MRC PDF (2/2 pages have dominant 1-bit SMask + lower-DPI background).
        const doc = await PDFDocument.create();
        addMrcPageToDocument(doc, {tag: 'S2-P1', widthPt: 288, heightPt: 432, bgPx: [400, 600], fgPx: [1200, 1800]});
        addMrcPageToDocument(doc, {tag: 'S2-P2', widthPt: 288, heightPt: 432, bgPx: [400, 600], fgPx: [1200, 1800]});
        const sourcePdfPath = join(scratch, 's2-compact.pdf');
        await writeFile(sourcePdfPath, await doc.save({useObjectStreams: false}));

        const sourcePageMetadataByPage = Object.fromEntries(
            [1, 2].map((pageNumber) => [
                String(pageNumber),
                {
                    pageNumber: requirePageNumber(pageNumber),
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 288,
                    heightPoints: 432,
                    rotation: 0 as const,
                    sourceDpi: 300,
                    dominantImageWidthPx: 1200,
                    dominantImageHeightPx: 1800,
                    dominantImageWidthPoints: 288,
                    dominantImageHeightPoints: 432,
                },
            ]),
        );

        const options: IScanCleanupOptions = {
            layoutMode: 'auto',
            outputMode: 'auto',
            readingOrder: 'ltr',
            thickness: 0,
            crop: false,
            matchPageSize: false,
            pageAlignment: 'top-center',
            marginsMm: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
            despeckle: false,
            skipBlankPages: false,
            preserveOriginalQuality: false,
            pageOverrides: {},
        };
        const policy: IScanCleanupRuntimePolicy = {
            rasterConcurrency: 1,
            logicalCpus: 4,
            totalRamBytes: 16 * 1024 * 1024 * 1024,
        };

        const runWasmCommands: string[] = [];
        const baseRunCommand: TScanCleanupRunCommand = async (command, args) => {
            if (command === WASM_PATH) {
                runWasmCommands.push(args[0] ?? '');
                return executeDesktopPageOpsCommand(wasmRunner, args);
            }
            if (args[0] === '--check') {
                return {exitCode: 0, stdout: '', stderr: ''};
            }
            if (args[0] === '--empty') {
                await writeFile(args.at(-1)!, await readFile(args[args.indexOf('--pages') + 1]!));
                return {exitCode: 0, stdout: '', stderr: ''};
            }
            if (command === '/combine') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                // Write a valid but bloated 2-page PDF (>8 MiB fixed compact-source allowance)
                // so the compact-majority growth ceiling MUST trip when I1 detected compact layers!
                const bloated = await PDFDocument.create();
                const padRef = bloated.context.register(PDFRawStream.of(bloated.context.obj({}), Buffer.alloc(9 * 1024 * 1024, 0x58)));
                const p1 = bloated.addPage([288, 432]);
                p1.node.set(PDFName.of('EVBPad'), padRef);
                bloated.addPage([288, 432]);
                await writeFile(outputPath, await bloated.save({useObjectStreams: false}));
                return {exitCode: 0, stdout: '', stderr: ''};
            }
            return {exitCode: 0, stdout: '', stderr: ''};
        };

        const validPpm1x1 = Buffer.concat([Buffer.from('P6\n1 1\n255\n', 'ascii'), Buffer.from([0xff, 0xff, 0xff])]);
        const makeDeps = (): IRunScanCleanupPipelineDependencies => ({
            getPageCount: async () => 2,
            getPageSizeStore: async () => createArrayBackedPdfPageSizeStore(Object.values(sourcePageMetadataByPage)),
            detectSourceDpi: (pdfPath, log, signal, pages, onProgress, _runCmd, detectOptions) =>
                detectSourceDpiDetails(pdfPath, log, signal, pages, onProgress, baseRunCommand, detectOptions),
            renderPage: async (_paths, _log, _pageNumber, _source, outputPath) => {
                await writeFile(outputPath, validPpm1x1);
            },
            renderPagePpm: async (_paths, _log, _pageNumber, _source, outputPath) => {
                await writeFile(outputPath, validPpm1x1);
            },
            runSidecar: async (_binary, manifestPath) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                    pages: Array<{
                        pageMetadataPath: string;
                        options: {dpi: number};
                        outputs: Array<{outputPath: string; metadataPath: string}>;
                    }>;
                };
                for (const page of manifest.pages) {
                    await writeFile(
                        page.pageMetadataPath,
                        JSON.stringify({
                            layoutClassification: 'single-uncut-page',
                            cutterXPx: null,
                            rotationDegrees: 0,
                            excluded: false,
                            blankOutputsSkipped: 0,
                            outputCount: 1,
                        }),
                    );
                    await writeFile(page.outputs[0]!.outputPath, validPpm1x1);
                    await writeFile(
                        page.outputs[0]!.metadataPath,
                        JSON.stringify({
                            outputWidthPx: 1200,
                            outputHeightPx: 1800,
                            canvasWidthPx: 1200,
                            canvasHeightPx: 1800,
                            placementOffsetXPx: 0,
                            placementOffsetYPx: 0,
                            forwardTransform: null,
                            rotationDegrees: 0,
                            renderDpi: page.options.dpi,
                            layoutClassification: 'single-uncut-page',
                            skewApplied: false,
                            bilevelWritten: false,
                            layeredWritten: false,
                            outputMode: 'color',
                            contentBox: {xPx: 1, yPx: 1, widthPx: 10, heightPx: 10},
                            warnings: [],
                            warningEvents: [],
                        }),
                    );
                }
            },
            runCommand: baseRunCommand,
            getAvailableScratchBytes: async () => null,
            hashNativeBinary: async (bin) => sha256Hex(Buffer.from(bin, 'utf8')),
        });

        // Case A: pdfimages is absent, full-page image geometry is present on every page, and WASM I1 IS installed.
        // Conversion MUST still invoke I1, detect compact-majority pages, and reject the bloated output under the compact-source growth ceiling.
        const outWithWasm = join(scratch, 'out-with-wasm.pdf');
        await expect(
            runScanCleanupConversion(
                {
                    sourcePdfPath,
                    outputPdfPath: outWithWasm,
                    sourcePageMetadataByPage,
                    outputModeRecommendations: {'1': 'color', '2': 'color'},
                    options,
                },
                {
                    qpdfBinary: '/qpdf',
                    pdftoppmBinary: '/pdftoppm',
                    scanCleanupBinary: '/cleanup',
                    pdfImageCombineBinary: '/combine',
                    pdfPageOpsBinary: WASM_PATH!,
                    provenanceStampSupport: false,
                    tempDir: scratch,
                },
                new AbortController().signal,
                () => undefined,
                policy,
                () => undefined,
                makeDeps(),
            ),
        ).rejects.toThrow(/compact-source|output.*size|budget|ceiling/i);
        expect(runWasmCommands).toContain('inspect-scan-cleanup-pdf');

        // Case B: BOTH pdfimages and WASM I1 are absent -> geometry fallback MUST preserve incomplete coverage
        // and refuse full-document outputMode: 'auto' publication!
        const outWithoutProbes = join(scratch, 'out-without-probes.pdf');
        await expect(
            runScanCleanupConversion(
                {
                    sourcePdfPath,
                    outputPdfPath: outWithoutProbes,
                    sourcePageMetadataByPage,
                    outputModeRecommendations: {'1': 'color', '2': 'color'},
                    options,
                },
                {
                    qpdfBinary: '/qpdf',
                    pdftoppmBinary: '/pdftoppm',
                    scanCleanupBinary: '/cleanup',
                    pdfImageCombineBinary: '/combine',
                    pdfPageOpsBinary: '/non-wasm-page-ops',
                    provenanceStampSupport: false,
                    tempDir: scratch,
                },
                new AbortController().signal,
                () => undefined,
                policy,
                () => undefined,
                makeDeps(),
            ),
        ).rejects.toThrow(ScanCleanupStreamingEvidenceError);
    });

    it('preserves structural compactLayeredPageCountComplete when borrowing DPI from page geometry on a full-page stencil PDF (N1)', async () => {
        if (!WASM_PATH) {
            throw new Error('public/wasm/evb-pdf-page-ops.wasm is missing');
        }
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        // One-page 72x72 pt PDF with a single full-page 72x72 1-bit stencil (/ImageMask true).
        const doc = await PDFDocument.create();
        const stencilBytes = new Uint8Array(Math.ceil((72 * 72) / 8)).fill(0xaa);
        const stencilRef = doc.context.register(
            PDFRawStream.of(
                doc.context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: 72,
                    Height: 72,
                    BitsPerComponent: 1,
                    ImageMask: true,
                }),
                stencilBytes,
            ),
        );
        const page = doc.addPage([72, 72]);
        const xObjName = page.node.newXObject('ImStencil', stencilRef);
        page.pushOperators(
            PDFOperator.of(PDFOperatorNames.PushGraphicsState),
            PDFOperator.of(PDFOperatorNames.ConcatTransformationMatrix, [
                PDFNumber.of(72),
                PDFNumber.of(0),
                PDFNumber.of(0),
                PDFNumber.of(72),
                PDFNumber.of(0),
                PDFNumber.of(0),
            ]),
            PDFOperator.of(PDFOperatorNames.DrawObject, [xObjName]),
            PDFOperator.of(PDFOperatorNames.PopGraphicsState),
        );
        const sourcePdfPath = join(scratch, 'n1-stencil.pdf');
        await writeFile(sourcePdfPath, await doc.save({useObjectStreams: false}));

        const sourcePageMetadataByPage = {
            '1': {
                pageNumber: requirePageNumber(1),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 72,
                heightPoints: 72,
                rotation: 0 as const,
                sourceDpi: 72,
                dominantImageWidthPx: 72,
                dominantImageHeightPx: 72,
                dominantImageWidthPoints: 72,
                dominantImageHeightPoints: 72,
            },
        };

        const runWasmCommands: string[] = [];
        const baseRunCommand: TScanCleanupRunCommand = async (command, args) => {
            if (command === WASM_PATH) {
                runWasmCommands.push(args[0] ?? '');
                return executeDesktopPageOpsCommand(wasmRunner, args);
            }
            if (args[0] === '--check') {
                return {exitCode: 0, stdout: '', stderr: ''};
            }
            if (args[0] === '--empty') {
                await writeFile(args.at(-1)!, await readFile(args[args.indexOf('--pages') + 1]!));
                return {exitCode: 0, stdout: '', stderr: ''};
            }
            if (command === '/combine') {
                const outputPath = args[args.indexOf('--output') + 1]!;
                const outDoc = await PDFDocument.create();
                outDoc.addPage([72, 72]);
                await writeFile(outputPath, await outDoc.save({useObjectStreams: false}));
                return {exitCode: 0, stdout: '', stderr: ''};
            }
            return {exitCode: 0, stdout: '', stderr: ''};
        };

        // First verify the structural probe itself reports detected: false + compactLayeredPageCountComplete: true.
        const structuralProbe = await detectSourceDpiDetails(
            sourcePdfPath,
            () => undefined,
            undefined,
            undefined,
            undefined,
            baseRunCommand,
            {
                pdfPageOpsBinary: WASM_PATH,
            },
        );
        expect(structuralProbe.detected).toBe(false);
        expect(structuralProbe.compactLayeredPageCount).toBe(0);
        expect(structuralProbe.compactLayeredPageCountComplete).toBe(true);

        const validPpm1x1 = Buffer.concat([Buffer.from('P6\n1 1\n255\n', 'ascii'), Buffer.from([0xff, 0xff, 0xff])]);
        const deps: IRunScanCleanupPipelineDependencies = {
            getPageCount: async () => 1,
            getPageSizeStore: async () => createArrayBackedPdfPageSizeStore(Object.values(sourcePageMetadataByPage)),
            detectSourceDpi: (pdfPath, log, signal, pages, onProgress, _runCmd, detectOptions) =>
                detectSourceDpiDetails(pdfPath, log, signal, pages, onProgress, baseRunCommand, detectOptions),
            renderPage: async (_paths, _log, _pageNumber, _source, outputPath) => {
                await writeFile(outputPath, validPpm1x1);
            },
            renderPagePpm: async (_paths, _log, _pageNumber, _source, outputPath) => {
                await writeFile(outputPath, validPpm1x1);
            },
            runSidecar: async (_binary, manifestPath) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                    pages: Array<{
                        pageMetadataPath: string;
                        options: {dpi: number};
                        outputs: Array<{outputPath: string; metadataPath: string}>;
                    }>;
                };
                for (const manifestPage of manifest.pages) {
                    await writeFile(
                        manifestPage.pageMetadataPath,
                        JSON.stringify({
                            layoutClassification: 'single-uncut-page',
                            cutterXPx: null,
                            rotationDegrees: 0,
                            excluded: false,
                            blankOutputsSkipped: 0,
                            outputCount: 1,
                        }),
                    );
                    await writeFile(manifestPage.outputs[0]!.outputPath, validPpm1x1);
                    await writeFile(
                        manifestPage.outputs[0]!.metadataPath,
                        JSON.stringify({
                            outputWidthPx: 72,
                            outputHeightPx: 72,
                            canvasWidthPx: 72,
                            canvasHeightPx: 72,
                            placementOffsetXPx: 0,
                            placementOffsetYPx: 0,
                            forwardTransform: null,
                            rotationDegrees: 0,
                            renderDpi: manifestPage.options.dpi,
                            layoutClassification: 'single-uncut-page',
                            skewApplied: false,
                            bilevelWritten: false,
                            layeredWritten: false,
                            outputMode: 'color',
                            contentBox: {xPx: 1, yPx: 1, widthPx: 10, heightPx: 10},
                            warnings: [],
                            warningEvents: [],
                        }),
                    );
                }
            },
            runCommand: baseRunCommand,
            getAvailableScratchBytes: async () => null,
            hashNativeBinary: async (bin) => sha256Hex(Buffer.from(bin, 'utf8')),
        };

        const outputPdfPath = join(scratch, 'n1-stencil-out.pdf');
        const summary = await runScanCleanupConversion(
            {
                sourcePdfPath,
                outputPdfPath,
                sourcePageMetadataByPage,
                outputModeRecommendations: {'1': 'color'},
                options: {
                    layoutMode: 'auto',
                    outputMode: 'auto',
                    readingOrder: 'ltr',
                    thickness: 0,
                    crop: false,
                    matchPageSize: false,
                    pageAlignment: 'top-center',
                    marginsMm: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
                    despeckle: false,
                    skipBlankPages: false,
                    preserveOriginalQuality: false,
                    pageOverrides: {},
                },
            },
            {
                qpdfBinary: '/qpdf',
                pdftoppmBinary: '/pdftoppm',
                scanCleanupBinary: '/cleanup',
                pdfImageCombineBinary: '/combine',
                pdfPageOpsBinary: WASM_PATH,
                provenanceStampSupport: false,
                tempDir: scratch,
            },
            new AbortController().signal,
            () => undefined,
            {
                rasterConcurrency: 1,
                logicalCpus: 4,
                totalRamBytes: 16 * 1024 * 1024 * 1024,
            },
            () => undefined,
            deps,
        );
        expect(runWasmCommands).toContain('inspect-scan-cleanup-pdf');
        expect(summary.outputPages).toBe(1);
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
    it('preserves exact six evb_host.* Wasm imports with zero unexpected additions', async () => {
        expect(WASM_PATH).toBeTruthy();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const imports = WebAssembly.Module.imports(wasmModule);
        expect(imports).toHaveLength(6);
        expect(imports.every((imp) => imp.module === 'evb_host' && imp.kind === 'function')).toBe(true);
        expect(imports.map((imp) => imp.name).sort()).toEqual([
            'evb_host_random_fill',
            'evb_host_sink_read',
            'evb_host_sink_write',
            'evb_host_source_copy',
            'evb_host_source_len',
            'evb_host_source_read',
        ]);
    });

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

    it('runs Operation 47 (render-scan-cleanup-raster) on wrapped 16x24 JP2 backgrounds with compatibility: exact and 0/1,152 channel diffs vs pdftoppm -r 72, plus >4 GiB sparse positional reads', async () => {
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

        // Sparse >4 GiB PDF positional read via Operation 47!
        const sparsePath = join(scratch, 'sparse-op47-over-4gib.pdf');
        const head = Buffer.from('%PDF-1.7\n%\xe2\xe3\xcf\xd3\n', 'binary');
        const padBase = 0x1_0000_1000;
        const tailParts: Buffer[] = [];
        const offsets: number[] = [];
        let cursor = padBase;
        const pushObj = (objText: string | Buffer) => {
            offsets.push(cursor);
            const buf = typeof objText === 'string' ? Buffer.from(objText, 'ascii') : objText;
            tailParts.push(buf);
            cursor += buf.byteLength;
        };
        pushObj('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n');
        pushObj('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n');
        pushObj(
            '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 16 24] /Resources << /XObject << /Im 4 0 R >> >> /Contents 5 0 R >>\nendobj\n',
        );
        pushObj(
            Buffer.concat([
                Buffer.from(
                    `4 0 obj\n<< /Type /XObject /Subtype /Image /Width 16 /Height 24 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode /Length ${String(REAL_JP2_16X24_BG1.byteLength)} >>\nstream\n`,
                    'ascii',
                ),
                REAL_JP2_16X24_BG1,
                Buffer.from('\nendstream\nendobj\n', 'ascii'),
            ]),
        );
        const contentStr = 'q 16 0 0 24 0 0 cm /Im Do Q';
        pushObj(`5 0 obj\n<< /Length ${String(contentStr.length)} >>\nstream\n${contentStr}\nendstream\nendobj\n`);
        const xrefOffset = cursor;
        let xref = `xref\n0 6\n0000000000 65535 f \n`;
        for (const off of offsets) {
            xref += `${String(off).padStart(10, '0')} 00000 n \n`;
        }
        xref += `trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n${String(xrefOffset)}\n%%EOF\n`;
        tailParts.push(Buffer.from(xref, 'ascii'));
        const tailBuf = Buffer.concat(tailParts);

        const fh = await open(sparsePath, 'w');
        try {
            await fh.write(head, 0, head.byteLength, 0);
            await fh.write(tailBuf, 0, tailBuf.byteLength, padBase);
        } finally {
            await fh.close();
        }

        const sparsePpmOut = join(scratch, 'sparse-op47.ppm');
        const sparseRes = executeDesktopPageOpsCommand(wasmRunner, [
            'render-scan-cleanup-raster',
            '--input',
            sparsePath,
            '--output',
            sparsePpmOut,
            '--request-json',
            JSON.stringify({
                pageNumber: 1,
                dpi: 72,
                renderBox: 'cropBox',
                includeAnnotations: false,
                maxPixels: 384,
            }),
        ]);
        const sparseReport = JSON.parse(sparseRes.stdout) as {status: string; compatibility: string; width: number; height: number};
        expect(sparseReport).toMatchObject({status: 'rendered', compatibility: 'exact', width: 16, height: 24});
        const jpx1Ppm = await readFile(join(scratch, 'jpx1-op47.ppm'));
        const sparsePpm = await readFile(sparsePpmOut);
        expect(sparsePpm.equals(jpx1Ppm)).toBe(true);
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

    it('P2-14 Gate 1: detects a late incomplete page past the 256-page window and refuses whole-book Auto while allowing partial-range conversion', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const doc = await PDFDocument.create();
        const {context} = doc;
        const pageSizes: IPdfPageSize[] = [];
        for (let p = 1; p <= 259; p += 1) {
            addPlainImagePage(doc, 288, 432, 600, 900);
            pageSizes.push({
                pageNumber: requirePageNumber(p),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 288,
                heightPoints: 432,
                rotation: 0,
            });
        }
        // Page 260 (window 2, past 256 pages): /SMaskInData 1 -> incomplete inventory.
        const latePage = doc.addPage([288, 432]);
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
                makeSyntheticJpxPayload('LATE-INCOMPLETE-P260'),
            ),
        );
        latePage.node.set(PDFName.of('Resources'), context.obj({XObject: context.obj({Im: jpxRef})}));
        latePage.node.set(PDFName.of('Contents'), context.register(context.stream('q 288 0 0 432 0 0 cm /Im Do Q\n')));
        pageSizes.push({
            pageNumber: requirePageNumber(260),
            xPoints: 0,
            yPoints: 0,
            widthPoints: 288,
            heightPoints: 432,
            rotation: 0,
        });

        const pdfPath = join(scratch, 'large-260p-late-incomplete.pdf');
        await writeFile(pdfPath, await doc.save({useObjectStreams: false}));

        const calls: Array<{command: string; args: string[]}> = [];
        const runner = createDirectWasmAndNativeRunner(wasmRunner, WASM_PATH!, calls);
        const wholeResult = await detectSourceDpiDetails(pdfPath, () => undefined, undefined, undefined, undefined, runner, {
            pdfPageOpsBinary: WASM_PATH!,
        });
        const windowCalls = calls.filter((c) => c.args[0] === 'inspect-scan-cleanup-pdf' && !c.args.includes('--close-session'));
        expect(windowCalls.map((c) => c.args[c.args.indexOf('--pages-range') + 1])).toEqual(['1:256', '257:260']);
        expect(wholeResult.compactLayeredPageCountComplete).toBe(false);
        expect(await wholeResult.getPageRaster(1)).toEqual({dpi: 150, width: 600, height: 900});
        expect(await wholeResult.getPageRaster(260)).toBeUndefined();

        // Partial-range probe over pages 1..2 never claims whole-document completeness.
        const partialResult = await detectSourceDpiDetails(pdfPath, () => undefined, undefined, [1, 2], undefined, runner, {
            pdfPageOpsBinary: WASM_PATH!,
        });
        expect(partialResult.compactLayeredPageCountComplete).toBe(false);
        expect(await partialResult.getPageRaster(1)).toEqual({dpi: 150, width: 600, height: 900});
        expect(await partialResult.getPageRaster(2)).toEqual({dpi: 150, width: 600, height: 900});

        // Whole-book Auto MUST refuse publication when the late page is incomplete.
        const validPpm1x1 = Buffer.concat([Buffer.from('P6\n1 1\n255\n', 'ascii'), Buffer.from([0xff, 0xff, 0xff])]);
        const baseRunCommand: TScanCleanupRunCommand = async (command, args) => {
            if (command === WASM_PATH) {
                return executeDesktopPageOpsCommand(wasmRunner, args);
            }
            if (args[0] === '--check') {
                return {exitCode: 0, stdout: '', stderr: ''};
            }
            if (args[0] === '--empty') {
                const outDoc = await PDFDocument.create();
                outDoc.addPage([288, 432]);
                outDoc.addPage([288, 432]);
                await writeFile(args.at(-1)!, await outDoc.save({useObjectStreams: false}));
                return {exitCode: 0, stdout: '', stderr: ''};
            }
            const outputIdx = args.indexOf('--output');
            if (outputIdx >= 0) {
                const outDoc = await PDFDocument.create();
                outDoc.addPage([288, 432]);
                outDoc.addPage([288, 432]);
                await writeFile(args[outputIdx + 1]!, await outDoc.save({useObjectStreams: false}));
            }
            return {exitCode: 0, stdout: '', stderr: ''};
        };
        const deps: IRunScanCleanupPipelineDependencies = {
            getPageCount: async () => 260,
            getPageSizeStore: async () => createArrayBackedPdfPageSizeStore(pageSizes),
            detectSourceDpi: (p, log, signal, pages, onProgress, _runCmd, opts) =>
                detectSourceDpiDetails(p, log, signal, pages, onProgress, baseRunCommand, opts),
            renderPage: async (_paths, _log, _pageNumber, _source, outputPath) => {
                await writeFile(outputPath, validPpm1x1);
            },
            renderPagePpm: async (_paths, _log, _pageNumber, _source, outputPath) => {
                await writeFile(outputPath, validPpm1x1);
            },
            runSidecar: async (_binary, manifestPath) => {
                const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
                    pages: Array<{pageMetadataPath: string; outputs: Array<{outputPath: string; metadataPath: string}>}>;
                };
                for (const p of manifest.pages) {
                    await writeFile(
                        p.pageMetadataPath,
                        JSON.stringify({
                            layoutClassification: 'single-uncut-page',
                            cutterXPx: null,
                            rotationDegrees: 0,
                            excluded: false,
                            blankOutputsSkipped: 0,
                            outputCount: 1,
                        }),
                    );
                    await writeFile(p.outputs[0]!.outputPath, validPpm1x1);
                    await writeFile(
                        p.outputs[0]!.metadataPath,
                        JSON.stringify({
                            outputWidthPx: 600,
                            outputHeightPx: 900,
                            canvasWidthPx: 600,
                            canvasHeightPx: 900,
                            placementOffsetXPx: 0,
                            placementOffsetYPx: 0,
                            forwardTransform: null,
                            rotationDegrees: 0,
                            renderDpi: 150,
                            layoutClassification: 'single-uncut-page',
                            skewApplied: false,
                            bilevelWritten: false,
                            layeredWritten: false,
                            outputMode: 'bw',
                            contentBox: {xPx: 1, yPx: 1, widthPx: 10, heightPx: 10},
                            warnings: [],
                            warningEvents: [],
                        }),
                    );
                }
            },
            runCommand: baseRunCommand,
            getAvailableScratchBytes: async () => 10 * 1024 * 1024 * 1024,
            hashNativeBinary: async (bin) => sha256Hex(Buffer.from(bin, 'utf8')),
        };
        const policy: IScanCleanupRuntimePolicy = {logicalCpus: 2, rasterConcurrency: 1, totalRamBytes: 8 * 1024 * 1024 * 1024};
        const workerPaths = {
            qpdfBinary: '/qpdf',
            pdftoppmBinary: '/pdftoppm',
            scanCleanupBinary: '/scan-cleanup',
            pdfImageCombineBinary: '/combine',
            pdfPageOpsBinary: WASM_PATH!,
            provenanceStampSupport: false,
            tempDir: scratch,
        };

        await expect(
            runScanCleanupConversion(
                {
                    sourcePdfPath: pdfPath,
                    outputPdfPath: join(scratch, 'refused-whole-book.pdf'),
                    options: makeAutoScanCleanupOptions(),
                },
                workerPaths,
                new AbortController().signal,
                () => undefined,
                policy,
                () => undefined,
                deps,
            ),
        ).rejects.toBeInstanceOf(ScanCleanupStreamingEvidenceError);

        // Partial-range Auto conversion over pages 1..2 succeeds cleanly.
        const partialOutPath = join(scratch, 'partial-range-out.pdf');
        const fullAutoOptions: IScanCleanupOptions = {
            layoutMode: 'auto',
            outputMode: 'auto',
            readingOrder: 'ltr',
            thickness: 0,
            crop: false,
            matchPageSize: false,
            pageAlignment: 'top-center',
            marginsMm: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
            despeckle: false,
            skipBlankPages: false,
            preserveOriginalQuality: false,
            pageOverrides: {},
        };
        const partialSummary = await runScanCleanupConversion(
            {
                sourcePdfPath: pdfPath,
                outputPdfPath: partialOutPath,
                options: fullAutoOptions,
                outputModeRecommendations: {'1': 'bw', '2': 'bw'},
                sourcePageRange: {startPageNumber: 1, endPageNumber: 2},
            },
            workerPaths,
            new AbortController().signal,
            () => undefined,
            policy,
            () => undefined,
            deps,
        );
        expect(partialSummary.outputPages).toBe(2);
        expect(existsSync(partialOutPath)).toBe(true);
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

    it('P2-14 Gate 3: extractPdfMrcLayers (I3) promotes ONE verified directory matching external pdfimages -png oracle, and capability gate stays true with no Poppler', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);
        const imgHeader = '/Type /XObject /Subtype /Image /Width 16 /Height 24';

        for (const variant of [
            {name: 'default', decode: '[0 1]'},
            {name: 'inverted', decode: '[1 0]'},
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
            const pdfPath = join(scratch, `gate3-preview-${variant.name}.pdf`);
            await writeFile(pdfPath, pdfBytes);

            const pageScratch = join(scratch, `gate3-out-${variant.name}`);
            await mkdir(pageScratch, {recursive: true});
            const calls: Array<{command: string; args: string[]}> = [];
            const layers = await extractPdfMrcLayers({
                pdfPath,
                pageNumber: 1,
                backgroundOutputPath: join(pageScratch, 'source-mrc-background.png'),
                foregroundOutputPath: join(pageScratch, 'source-mrc-foreground.jp2'),
                selectionMaskOutputPath: join(pageScratch, 'source-mrc-selection.png'),
                pdfPageOpsBinary: WASM_PATH!,
                runCommand: createDirectWasmAndNativeRunner(wasmRunner, WASM_PATH!, calls),
                log: () => undefined,
            });
            expect(layers).not.toBeNull();
            expect(calls).toHaveLength(1);
            expect(calls[0]!.args[0]).toBe('extract-mrc-decoded');

            // All three files promoted atomically inside ONE directory under pageScratch.
            const entries = await readdir(pageScratch);
            expect(entries).toHaveLength(1);
            const promotedDir = join(pageScratch, entries[0]!);
            expect(layers!.backgroundPath).toBe(join(promotedDir, 'source-mrc-background.png'));
            expect(layers!.foregroundPath).toBe(join(promotedDir, 'source-mrc-foreground.jp2'));
            expect(layers!.selectionMaskPath).toBe(join(promotedDir, 'source-mrc-selection.png'));
            expect(sha256Hex(await readFile(layers!.foregroundPath))).toBe(sha256Hex(REAL_JP2_16X24_BG2));

            // Compare decoded mask and background pixel-for-pixel against external `pdfimages -png` oracle!
            const oraclePrefix = join(scratch, `gate3-oracle-${variant.name}`);
            await execFileAsync(ORACLE_PDFIMAGES, ['-png', pdfPath, oraclePrefix]);
            const maskPng = decodePng(await readFile(layers!.selectionMaskPath));
            const repackedMask = packGray8MaskPixels(maskPng.data as Uint8Array, 16, 24);
            const oracleMask = decodePng(await readFile(`${oraclePrefix}-002.png`));
            expect(Buffer.from(oracleMask.data as Uint8Array).equals(repackedMask)).toBe(true);
            const bgPng = decodePng(await readFile(layers!.backgroundPath));
            const oracleBg = decodePng(await readFile(`${oraclePrefix}-000.png`));
            expect(Buffer.from(bgPng.data as Uint8Array).equals(Buffer.from(oracleBg.data as Uint8Array))).toBe(true);
        }

        // Capability gate MUST be true with `resources/poppler` absent and Poppler stripped from PATH.
        expect(existsSync(join(process.cwd(), 'resources', 'poppler'))).toBe(false);
        const origPath = process.env.PATH;
        try {
            const stripped = createProductEnvWithoutPopplerOracle(process.env, {shadowDirRoot: scratch});
            process.env.PATH = stripped.PATH ?? '';
            await expect(assertPdfPageOpsRasterCapabilities(wasmRunner)).resolves.toBeUndefined();
        } finally {
            process.env.PATH = origPath;
        }
    });

    it('P2-14 Gate 4: shared-symbol JBIG2Globals fixture declines I2 & I3 with zero .jb2e written and reconstructs cleanly in both polarities', async () => {
        expect(WASM_PATH).toBeTruthy();
        const scratch = await createScratchDir();
        const wasmModule = await loadPdfPageOpsWasmModule(WASM_PATH!);
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule);

        const REAL_JP2_64X32_DARK = Buffer.from(
            'AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAIAAAAEAAAwcHAAAAAAAPY29scgEAAAAAABAAAAAAanAyY/9P/1EALwAAAAAAQAAAACAAAAAAAAAAAAAAAEAAAAAgAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAAmAAH/k8/gEAhRs6WAgICAgICAgICAgICAgICAgP/Z',
            'base64',
        );
        const REAL_JP2_64X32_LIGHT = Buffer.from(
            'AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAAIAAAAEAAAwcHAAAAAAAPY29scgEAAAAAABAAAAAAanAyY/9P/1EALwAAAAAAQAAAACAAAAAAAAAAAAAAAEAAAAAgAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAAmAAH/k9/wEAKAdUyAgICAgICAgICAgICAgICAgP/Z',
            'base64',
        );
        const REAL_JP2_16X8_DARK = Buffer.from(
            'AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAACAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAAAanAyY/9P/1EALwAAAAAAEAAAAAgAAAAAAAAAAAAAABAAAAAIAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAAlAAH/k8/gDAmbWICAgICAgICAgICAgICAgICA/9k=',
            'base64',
        );
        const REAL_JP2_16X8_LIGHT = Buffer.from(
            'AAAADGpQICANCocKAAAAFGZ0eXBqcDIgAAAAAGpwMiAAAAAtanAyaAAAABZpaGRyAAAACAAAABAAAwcHAAAAAAAPY29scgEAAAAAABAAAAAAanAyY/9P/1EALwAAAAAAEAAAAAgAAAAAAAAAAAAAABAAAAAIAAAAAAAAAAAAAwcBAQcBAQcBAf9SAAwAAAABAQUEBAAA/1wAIyJ3Hnbqdup2vG8AbwBu4mdMZ0xnZFADUANQRVfSV9JXYf9kABEAAUtha2FkdS12NS4yLjH/kAAKAAAAAAAjAAH/k98YEASAgICAgICAgICAgICAgICAgP/Z',
            'base64',
        );

        const doc = await PDFDocument.create();
        const {context} = doc;
        const globalsRef = context.register(PDFRawStream.of(context.obj({}), REAL_SHARED_JBIG2_GLOBALS));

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
            const fgBytes = spec.decode[0] === 0 ? REAL_JP2_64X32_LIGHT : REAL_JP2_64X32_DARK;
            const bgBytes = spec.decode[0] === 0 ? REAL_JP2_16X8_DARK : REAL_JP2_16X8_LIGHT;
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
                    fgBytes,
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
                        Filter: PDFName.of('JPXDecode'),
                    }),
                    bgBytes,
                ),
            );
            page.node.set(PDFName.of('Resources'), context.obj({XObject: context.obj({Bg: bgRef, Fg: fgRef})}));
            page.node.set(PDFName.of('Contents'), context.register(context.stream('q 64 0 0 32 0 0 cm /Bg Do /Fg Do Q\n')));
        }

        const pdfPath = join(scratch, 'gate4-shared-jbig2-globals.pdf');
        await writeFile(pdfPath, await doc.save({useObjectStreams: false}));

        // Control PDF with identical JPX Bg/Fg and a self-contained JBIG2 mask (no JBIG2Globals):
        // proves the I2 batch adapter accepts the exact same JPX layers when JBIG2Globals is absent!
        const controlDoc = await PDFDocument.create();
        const controlPage = controlDoc.addPage([64, 32]);
        const controlMaskRef = controlDoc.context.register(
            PDFRawStream.of(
                controlDoc.context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(64),
                    Height: PDFNumber.of(32),
                    ColorSpace: PDFName.of('DeviceGray'),
                    BitsPerComponent: PDFNumber.of(1),
                    Filter: PDFName.of('JBIG2Decode'),
                    Decode: [1, 0],
                }),
                makeSyntheticJbig2Payload('SELF-CONTAINED-CONTROL'),
            ),
        );
        const controlFgRef = controlDoc.context.register(
            PDFRawStream.of(
                controlDoc.context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(64),
                    Height: PDFNumber.of(32),
                    ColorSpace: PDFName.of('DeviceRGB'),
                    BitsPerComponent: PDFNumber.of(8),
                    Filter: PDFName.of('JPXDecode'),
                    SMask: controlMaskRef,
                }),
                REAL_JP2_64X32_DARK,
            ),
        );
        const controlBgRef = controlDoc.context.register(
            PDFRawStream.of(
                controlDoc.context.obj({
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Image'),
                    Width: PDFNumber.of(16),
                    Height: PDFNumber.of(8),
                    ColorSpace: PDFName.of('DeviceRGB'),
                    BitsPerComponent: PDFNumber.of(8),
                    Filter: PDFName.of('JPXDecode'),
                }),
                REAL_JP2_16X8_LIGHT,
            ),
        );
        controlPage.node.set(
            PDFName.of('Resources'),
            controlDoc.context.obj({XObject: controlDoc.context.obj({Bg: controlBgRef, Fg: controlFgRef})}),
        );
        controlPage.node.set(
            PDFName.of('Contents'),
            controlDoc.context.register(controlDoc.context.stream('q 64 0 0 32 0 0 cm /Bg Do /Fg Do Q\n')),
        );
        const controlPdfPath = join(scratch, 'gate4-control-self-contained.pdf');
        await writeFile(controlPdfPath, await controlDoc.save({useObjectStreams: false}));

        const extractScratch = join(scratch, 'extract');
        await mkdir(extractScratch, {recursive: true});
        const calls: Array<{command: string; args: string[]}> = [];
        const runner = createDirectWasmAndNativeRunner(wasmRunner, WASM_PATH!, calls);

        const controlBatchResult = await extractPdfMrcLayersBatch({
            pdfPath: controlPdfPath,
            targets: [
                {
                    pageNumber: 1,
                    backgroundOutputPath: join(scratch, 'control-bg.ppm'),
                    foregroundOutputPath: join(scratch, 'control-fg.jp2'),
                    selectionMaskOutputPath: join(scratch, 'control-mask.jb2e'),
                },
            ],
            pdfPageOpsBinary: WASM_PATH!,
            pdfImageCombineBinary: '/combine',
            combineImagesToPdf: async ({inputPaths, outputPath}) => {
                await wrapJp2FilesIntoPdf(inputPaths, outputPath, 16, 8);
            },
            runCommand: runner,
            log: () => undefined,
            rasterConcurrency: 1,
        });
        expect(controlBatchResult.size).toBe(1);

        // Both I2 batch and I3 single-page preview MUST decline both pages and write ZERO .jb2e files.
        const batchResult = await extractPdfMrcLayersBatch({
            pdfPath,
            targets: [1, 2].map((pageNumber) => ({
                pageNumber,
                backgroundOutputPath: join(extractScratch, `bg-${String(pageNumber)}.ppm`),
                foregroundOutputPath: join(extractScratch, `fg-${String(pageNumber)}.jp2`),
                selectionMaskOutputPath: join(extractScratch, `mask-${String(pageNumber)}.jb2e`),
            })),
            pdfPageOpsBinary: WASM_PATH!,
            pdfImageCombineBinary: '/combine',
            combineImagesToPdf: async ({inputPaths, outputPath}) => {
                await wrapJp2FilesIntoPdf(inputPaths, outputPath, 16, 8);
            },
            runCommand: runner,
            log: () => undefined,
            rasterConcurrency: 1,
        });
        expect(batchResult.size).toBe(0);

        for (const pageNumber of [1, 2]) {
            const previewResult = await extractPdfMrcLayers({
                pdfPath,
                pageNumber,
                backgroundOutputPath: join(extractScratch, `prev-bg-${String(pageNumber)}.png`),
                foregroundOutputPath: join(extractScratch, `prev-fg-${String(pageNumber)}.jp2`),
                selectionMaskOutputPath: join(extractScratch, `prev-mask-${String(pageNumber)}.png`),
                pdfPageOpsBinary: WASM_PATH!,
                runCommand: runner,
                log: () => undefined,
            });
            expect(previewResult).toBeNull();
        }
        // Assert ZERO .jb2e files ever exist in extractScratch.
        const allFiles = await readdir(extractScratch, {recursive: true});
        expect(allFiles.filter((f) => String(f).endsWith('.jb2e'))).toEqual([]);

        // Ground-truth glyph vs paper coordinates from external Poppler on the original shared-symbol JBIG2Globals PDF.
        // Page 1 (/Decode [0 1]) renders as negative polarity (bright H/E glyphs on dark background) while Page 2
        // (/Decode [1 0]) renders as positive polarity (dark H/E glyphs on bright background). Scan Cleanup normalizes
        // both polarities to dark text marks on bright paper at the exact H/E glyph coordinates!
        const refPrefix = join(scratch, 'gate4-ref');
        await execFileAsync(ORACLE_PDFTOPPM, ['-r', '72', pdfPath, refPrefix]);
        const refMarkAndPaperByPage = new Map<number, {mark: {x: number; y: number}; paper: {x: number; y: number}; ppmPath: string}>();
        for (const pageNumber of [1, 2]) {
            const ppmPath = `${refPrefix}-${String(pageNumber)}.ppm`;
            const refPpm = parseBinaryPpm(await readFile(ppmPath));
            expect(refPpm.width).toBe(64);
            expect(refPpm.height).toBe(32);
            const darkCoords: Array<{x: number; y: number}> = [];
            const lightCoords: Array<{x: number; y: number}> = [];
            for (let y = 0; y < refPpm.height; y += 1) {
                for (let x = 0; x < refPpm.width; x += 1) {
                    const idx = (y * refPpm.width + x) * 3;
                    const luma = (refPpm.pixels[idx]! + refPpm.pixels[idx + 1]! + refPpm.pixels[idx + 2]!) / 3;
                    if (luma < 100) {
                        darkCoords.push({x, y});
                    } else if (luma > 200) {
                        lightCoords.push({x, y});
                    }
                }
            }
            expect(darkCoords.length, `page ${pageNumber} reference dark pixels`).toBeGreaterThan(0);
            expect(lightCoords.length, `page ${pageNumber} reference light pixels`).toBeGreaterThan(0);
            // The H/E glyph strokes occupy the minority area; the surrounding page background occupies the majority area.
            const glyphCoords = darkCoords.length < lightCoords.length ? darkCoords : lightCoords;
            const paperCoords = darkCoords.length < lightCoords.length ? lightCoords : darkCoords;
            refMarkAndPaperByPage.set(pageNumber, {
                mark: glyphCoords[Math.floor(glyphCoords.length / 2)]!,
                paper: paperCoords[0]!,
                ppmPath,
            });
        }

        // Run the real desktop product conversion fallback: I2 declines `jbig2-globals` ->
        // zero `.jb2e` files written -> whole-page raster reconstruction via Wasm engine + host Wasm combine!
        const convScratch = join(scratch, 'gate4-conversion-scratch');
        await mkdir(convScratch, {recursive: true});
        const savedReconPdf = join(scratch, 'gate4-product-saved.pdf');
        const combineWasmPath = resolveHostImageCombineWasmPath();
        const cleanupWasmPath = resolveScanCleanupSingleWasmPath();
        expect(combineWasmPath).toBeTruthy();
        expect(cleanupWasmPath).toBeTruthy();

        const conversionOptions: IScanCleanupOptions = {
            preserveOriginalQuality: false,
            layoutMode: 'force-single',
            readingOrder: 'ltr',
            outputMode: 'bw',
            binarization: 'auto',
            thickness: 0,
            normalizeIllumination: false,
            despeckle: false,
            despeckleLevel: 'off',
            crop: false,
            matchPageSize: false,
            pageAlignment: 'top-center',
            marginsMm: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
            skipBlankPages: false,
            pageOverrides: {},
        };
        const conversionPolicy: IScanCleanupRuntimePolicy = {
            rasterConcurrency: 1,
            logicalCpus: 2,
            totalRamBytes: 4 * 1024 * 1024 * 1024,
        };
        const conversionRunner: TScanCleanupRunCommand = async (command, args, opts) => {
            if (command === resolveDesktopQpdfPath()) {
                await runNativeToolCommand(command, args, {
                    ...(opts?.signal === undefined ? {} : {signal: opts.signal}),
                    ...(opts?.timeoutMs === undefined ? {} : {timeoutMs: opts.timeoutMs}),
                });
                return {stdout: '', stderr: '', exitCode: 0};
            }
            return runner(command, args, opts);
        };

        // Product-side whole-page reconstruction uses PDF.js (the exact renderer behind pdfRasterHost),
        // keeping external Poppler strictly on the reference/verification oracle side!
        const {createCanvas} = await import('@napi-rs/canvas');
        const pdfjs = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const pdfjsWasmUrl = `${pathToFileURL(join(process.cwd(), 'node_modules', 'pdfjs-dist', 'wasm')).href}/`;
        const pdfBytesForHost = new Uint8Array(await readFile(pdfPath));
        const hostLoadingTask = pdfjs.getDocument({data: pdfBytesForHost, useSystemFonts: true, wasmUrl: pdfjsWasmUrl});
        const hostDoc = await hostLoadingTask.promise;
        const renderHostPdfjsPpm: IRunScanCleanupPipelineDependencies['renderPagePpm'] = async (
            _paths,
            _log,
            pageNumber,
            _sourcePdfPath,
            outputPath,
            dpi,
        ) => {
            const pdfPage = await hostDoc.getPage(pageNumber);
            const scale = dpi / 72;
            const viewport = pdfPage.getViewport({scale});
            const width = Math.max(1, Math.round(viewport.width));
            const height = Math.max(1, Math.round(viewport.height));
            const canvas = createCanvas(width, height);
            const ctx = canvas.getContext('2d');
            ctx.fillStyle = '#ffffff';
            ctx.fillRect(0, 0, width, height);
            await pdfPage.render({
                canvasContext: ctx as unknown as CanvasRenderingContext2D,
                viewport,
                canvas: canvas as unknown as HTMLCanvasElement,
            }).promise;
            const rgba = ctx.getImageData(0, 0, width, height).data;
            const rgb = Buffer.allocUnsafe(width * height * 3);
            for (let src = 0, dst = 0; src < rgba.length; src += 4, dst += 3) {
                rgb[dst] = rgba[src]!;
                rgb[dst + 1] = rgba[src + 1]!;
                rgb[dst + 2] = rgba[src + 2]!;
            }
            await writeFile(outputPath, Buffer.concat([Buffer.from(`P6\n${String(width)} ${String(height)}\n255\n`, 'ascii'), rgb]));
        };

        const extractedBatchTargetPages: number[] = [];
        let extractedBatchAcceptedCount = -1;
        try {
            const summary = await runScanCleanupConversion(
                {
                    sourcePdfPath: pdfPath,
                    outputPdfPath: savedReconPdf,
                    options: conversionOptions,
                },
                {
                    qpdfBinary: resolveDesktopQpdfPath(),
                    pdftoppmBinary: SCAN_CLEANUP_HOST_RASTER_SENTINEL,
                    scanCleanupBinary: cleanupWasmPath!,
                    pdfImageCombineBinary: combineWasmPath!,
                    pdfPageOpsBinary: WASM_PATH!,
                    tempDir: scratch,
                    scratchDir: convScratch,
                    rasterBackend: 'host',
                },
                new AbortController().signal,
                () => undefined,
                conversionPolicy,
                () => undefined,
                {
                    getAvailableScratchBytes: async () => 10 * 1024 * 1024 * 1024,
                    getPageCount: async () => 2,
                    getPageSizeStore: async () =>
                        createArrayBackedPdfPageSizeStore([
                            {
                                pageNumber: 1,
                                xPoints: 0,
                                yPoints: 0,
                                widthPoints: 64,
                                heightPoints: 32,
                                mediaXPoints: 0,
                                mediaYPoints: 0,
                                mediaWidthPoints: 64,
                                mediaHeightPoints: 32,
                                cropXPoints: 0,
                                cropYPoints: 0,
                                cropWidthPoints: 64,
                                cropHeightPoints: 32,
                                allImagesPageAligned: true,
                                dominantImageWidthPx: 64,
                                dominantImageHeightPx: 32,
                                dominantImageWidthPoints: 64,
                                dominantImageHeightPoints: 32,
                                rotation: 0,
                                userUnit: 1,
                            },
                            {
                                pageNumber: 2,
                                xPoints: 0,
                                yPoints: 0,
                                widthPoints: 64,
                                heightPoints: 32,
                                mediaXPoints: 0,
                                mediaYPoints: 0,
                                mediaWidthPoints: 64,
                                mediaHeightPoints: 32,
                                cropXPoints: 0,
                                cropYPoints: 0,
                                cropWidthPoints: 64,
                                cropHeightPoints: 32,
                                allImagesPageAligned: true,
                                dominantImageWidthPx: 64,
                                dominantImageHeightPx: 32,
                                dominantImageWidthPoints: 64,
                                dominantImageHeightPoints: 32,
                                rotation: 0,
                                userUnit: 1,
                            },
                        ]),
                    detectSourceDpi: (targetPdf, log, signal, pages, onProgress) =>
                        detectSourceDpiDetails(targetPdf, log, signal, pages, onProgress, conversionRunner, {
                            pdfPageOpsBinary: WASM_PATH!,
                        }),
                    extractMrcLayersBatch: async (input) => {
                        extractedBatchTargetPages.push(...input.targets.map((target) => target.pageNumber));
                        const layers = await extractPdfMrcLayersBatch({...input, runCommand: conversionRunner});
                        extractedBatchAcceptedCount = layers.size;
                        return layers;
                    },
                    renderPage: renderHostPdfjsPpm,
                    renderPagePpm: renderHostPdfjsPpm,
                    runCommand: conversionRunner,
                    runSidecar: (bin, manifestPath, sig, log, onProgress, opts) =>
                        runScanCleanupEngineManifest(bin, manifestPath, sig, log, onProgress, opts),
                    combineCompactManifest: async (input) => {
                        await runPdfImageCombineHostInWorker({
                            wasmPath: input.wasmPath,
                            compactManifestPath: input.manifestPath,
                            outputPath: input.outputPath,
                            maxPages: input.outputPageCount,
                            maxOutputBytes: input.maxOutputBytes,
                            allowLargeOutput: true,
                            maxWorkers: 1,
                            signal: input.signal,
                        });
                    },
                },
            );
            expect(summary.outputPages).toBe(2);
            // Prove the desktop conversion ACTUALLY attempted I2 batch extraction on both pages and declined jbig2-globals!
            expect(extractedBatchTargetPages).toEqual([1, 2]);
            expect(extractedBatchAcceptedCount).toBe(0);
        } finally {
            await hostLoadingTask.destroy();
        }

        // Zero `.jb2e` files were written during the real desktop conversion fallback!
        const convFiles = await readdir(convScratch, {recursive: true});
        expect(convFiles.filter((f) => String(f).endsWith('.jb2e'))).toEqual([]);

        // Independent external viewer check: verify EXACT known mark and paper locations on both saved pages!
        // An inverted result would fail BOTH mark (dark) and paper (light) coordinate assertions.
        const verifyPrefix = join(scratch, 'gate4-verify');
        await execFileAsync(ORACLE_PDFTOPPM, ['-r', '72', savedReconPdf, verifyPrefix]);
        for (const pageNumber of [1, 2]) {
            const rendered = parseBinaryPpm(await readFile(`${verifyPrefix}-${String(pageNumber)}.ppm`));
            const refCoords = refMarkAndPaperByPage.get(pageNumber)!;
            const sampleLuma = (coord: {x: number; y: number}) => {
                const sx = Math.min(rendered.width - 1, Math.round((coord.x / 64) * rendered.width));
                const sy = Math.min(rendered.height - 1, Math.round((coord.y / 32) * rendered.height));
                const idx = (sy * rendered.width + sx) * 3;
                return (rendered.pixels[idx]! + rendered.pixels[idx + 1]! + rendered.pixels[idx + 2]!) / 3;
            };
            expect(sampleLuma(refCoords.mark), `page ${pageNumber} mark at (${refCoords.mark.x},${refCoords.mark.y})`).toBeLessThan(100);
            expect(sampleLuma(refCoords.paper), `page ${pageNumber} paper at (${refCoords.paper.x},${refCoords.paper.y})`).toBeGreaterThan(
                200,
            );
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
